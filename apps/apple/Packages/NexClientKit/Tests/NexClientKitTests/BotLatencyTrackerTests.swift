import XCTest
@testable import NexClientKit

final class BotLatencyTrackerTests: XCTestCase {
    func testMeasuresMonotonicFirstVisibleCharacterOncePerTask() {
        let base = ContinuousClock.now
        var current = base
        let tracker = BotLatencyTracker { current }

        tracker.beginSubmit(clientID: "c1", botID: "b1", foreground: true)
        tracker.bindTask(clientID: "c1", taskID: "t1")

        // Placeholders, empty whitespace, thinking, and tool-only updates must be ignored.
        current = base.advanced(by: .milliseconds(120))
        XCTAssertNil(tracker.observeVisible(taskID: "t1", text: "   \n", foreground: true))
        XCTAssertNil(tracker.observeVisible(taskID: "t1", text: "思考中...", foreground: true))
        XCTAssertNil(tracker.observeVisible(taskID: "t1", text: "x", foreground: true, isPlaceholder: true))
        XCTAssertNil(tracker.observeVisible(taskID: "t1", text: "x", foreground: true, isThinking: true))
        XCTAssertNil(tracker.observeVisible(taskID: "t1", text: "x", foreground: true, isToolOnly: true))

        // First real visible body character emits exact monotonic latency.
        current = base.advanced(by: .milliseconds(385))
        let sample = tracker.observeVisible(taskID: "t1", text: "你好，这是正文", foreground: true, platform: .macos)
        XCTAssertEqual(sample, ClientLatencySample(botID: "b1", taskID: "t1", firstVisibleMs: 385, platform: .macos))

        // Subsequent chunks for the same task do not double-report.
        current = base.advanced(by: .milliseconds(900))
        XCTAssertNil(tracker.observeVisible(taskID: "t1", text: "你好，这是正文，继续", foreground: true, platform: .macos))
    }

    func testExcludesReplaysBackgroundViewsAndErrors() {
        let base = ContinuousClock.now
        var current = base
        let tracker = BotLatencyTracker { current }

        // Background submit is not tracked.
        tracker.beginSubmit(clientID: "bg", botID: "b1", foreground: false)
        tracker.bindTask(clientID: "bg", taskID: "t-bg")
        XCTAssertNil(tracker.observeVisible(taskID: "t-bg", text: "正文", foreground: true))

        // Replay disqualifies pending task.
        tracker.beginSubmit(clientID: "c2", botID: "b1", foreground: true)
        tracker.bindTask(clientID: "c2", taskID: "t-replay")
        current = base.advanced(by: .milliseconds(200))
        XCTAssertNil(tracker.observeVisible(taskID: "t-replay", text: "回放", foreground: true, isReplay: true))
        XCTAssertNil(tracker.observeVisible(taskID: "t-replay", text: "新正文", foreground: true, isReplay: false))

        // Leaving foreground invalidates pending tasks so no bogus background delay is reported.
        tracker.beginSubmit(clientID: "c3", botID: "b1", foreground: true)
        tracker.bindTask(clientID: "c3", taskID: "t-inactive")
        tracker.invalidateAll()
        current = base.advanced(by: .milliseconds(500))
        XCTAssertNil(tracker.observeVisible(taskID: "t-inactive", text: "正文", foreground: true, platform: .ios))

        // Error kind never counts as first visible body.
        tracker.beginSubmit(clientID: "c4", botID: "b1", foreground: true)
        tracker.bindTask(clientID: "c4", taskID: "t-err")
        XCTAssertNil(tracker.observeVisible(taskID: "t-err", text: "错误提示", kind: "error", foreground: true))
    }

    func testMemorySummaryDecodesOptionalBotLatencyCompatibly() throws {
        let json = """
        {
          "enabled": true,
          "model": "claude",
          "version": 3,
          "totalTokens": 1200,
          "incomplete": false,
          "botLatency": {
            "runs": 5,
            "stages": {
              "firstAnswerCallMs": { "samples": 5, "avgMs": 420 },
              "clientFirstVisibleMs": { "samples": 0, "avgMs": null }
            }
          }
        }
        """
        let summary = try JSONDecoder().decode(MemorySummary.self, from: Data(json.utf8))
        XCTAssertEqual(summary.botLatency?["runs"]?.intValue, 5)
        XCTAssertEqual(summary.botLatency?["stages"]?["clientFirstVisibleMs"]?["samples"]?.intValue, 0)
    }
}
