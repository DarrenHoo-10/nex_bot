import Carbon.HIToolbox
import CoreGraphics
import Foundation
import Testing
@testable import NexComputerCore

struct InputTests {
    @Test func registration() {
        let names = ["click", "double_click", "right_click", "move_cursor", "type_text", "set_value",
                     "press_key", "hotkey", "scroll", "drag", "invoke_menu", "run_steps"]
        for name in names {
            #expect(ToolRegistry.spec(name)?.isWrite == true)
            #expect(ToolRegistry.spec(name)?.inputSchema["properties"]?["delivery_mode"] != nil)
        }
    }

    @Test func pointerIsAFractionOfTheWindow() throws {
        let bounds = CGRect(x: 200, y: 300, width: 640, height: 480)
        #expect(InputTarget.pointer(CGPoint(x: 360, y: 420), in: bounds) == ["x": .double(0.25), "y": .double(0.25)])
        #expect(InputTarget.pointer(CGPoint(x: 200, y: 780), in: bounds) == ["x": .double(0), "y": .double(1)])
        #expect(InputTarget.pointer(CGPoint(x: 200 + 640.0 / 3, y: 300), in: bounds) == ["x": .double(0.3333), "y": .double(0)])
        #expect(InputTarget.pointer(CGPoint(x: 199, y: 400), in: bounds) == nil)
        #expect(InputTarget.pointer(CGPoint(x: 300, y: 781), in: bounds) == nil)
        #expect(InputTarget.pointer(CGPoint(x: 0, y: 0), in: .zero) == nil)

        let marked = inputResult("pid-events").pointing(["x": .double(0.5), "y": .double(0.5)])
        #expect(marked.structured?["via"] == .string("pid-events"))
        #expect(marked.structured?["pointer"] == ["x": .double(0.5), "y": .double(0.5)])
        #expect(inputResult("pid-events").pointing(nil).structured?["pointer"] == nil)
        let failed = ToolResult.error("timeout", "No reply").pointing(["x": .double(0.5), "y": .double(0.5)])
        #expect(failed.structured?["pointer"] == nil)
    }

    @Test func backgroundEventsCarryWindowRouting() throws {
        let window = WindowInfo(pid: 1, windowId: 4242, appName: "A", title: "T",
                                bounds: CGRect(x: 200, y: 300, width: 640, height: 480), layer: 0,
                                isOnScreen: true, zIndex: 1, alpha: 1)
        let click = try #require(CGEvent(mouseEventSource: nil, mouseType: .leftMouseDown,
                                         mouseCursorPosition: CGPoint(x: 500, y: 600), mouseButton: .left))
        EventStamp.stamp(click, window: window)
        #expect(click.getIntegerValueField(EventStamp.windowNumber) == 4242)
        #expect(click.getIntegerValueField(EventStamp.windowUnderPointer) == 4242)
        #expect(click.getIntegerValueField(EventStamp.windowThatCanHandle) == 4242)
        #expect(click.location == CGPoint(x: 500, y: 600))
        let key = try #require(CGEvent(keyboardEventSource: nil, virtualKey: 0, keyDown: true))
        EventStamp.stamp(key, window: window)
        #expect(key.getIntegerValueField(EventStamp.windowNumber) == 4242)
        #expect(key.getIntegerValueField(EventStamp.windowUnderPointer) == 0)
    }

    /// Both are private symbols looked up at runtime. Without them background pointer input misses its view
    /// and AX windows cannot be matched to CGWindowIDs, so a macOS release that drops either must fail here.
    @Test func privateSymbolsResolve() {
        #expect(EventStamp.canStampLocation)
        #expect(AXNode.canResolveWindowIDs)
    }

    @Test func ansiKeys() throws {
        let mapping: [String: Int] = [
            "Return": 36, "enter": 36, "tab": 48, "space": 49, "escape": 53, "esc": 53,
            "delete": 51, "backspace": 51, "forward_delete": 117, "home": 115, "end": 119,
            "left": 123, "right": 124, "down": 125, "up": 126, "page_up": 116, "page_down": 121,
            "f1": 122, "F12": 111, "a": 0, "Z": 6, "5": 23, "0": 29, ",": 43, ".": 47, "/": 44,
            ";": 41, "'": 39, "[": 33, "]": 30, "\\": 42, "-": 27, "=": 24, "`": 50,
        ]
        for (key, code) in mapping {
            let chord = try KeyChord(key: key, flags: [])
            #expect(Int(chord.code) == code)
        }
        let keys = "abcdefghijklmnopqrstuvwxyz0123456789".map(String.init) + (1...12).map { "f\($0)" }
        let codes = try keys.map { try KeyChord(key: $0, flags: []).code }
        #expect(Set(codes).count == keys.count)
        #expect(throws: ToolError.self) { try KeyChord(key: "f13", flags: []) }
    }

    @Test func modifiersAndHotkey() throws {
        let args = ToolArgs(["modifier": "CMD", "modifiers": ["shift", "alt", "ctrl", "fn"]])
        let flags = try KeyChord.flags(args)
        #expect(flags == [.maskCommand, .maskShift, .maskAlternate, .maskControl, .maskSecondaryFn])
        let chord = try KeyChord(keys: ["control", "command", "option", "H"])
        #expect(chord.code == kVK_ANSI_H)
        #expect(chord.key == "h")
        #expect(chord.flags == [.maskCommand, .maskControl, .maskAlternate])
        for invalid in [[], ["a"], ["cmd", "shift"], ["cmd", "x", "c"], ["h", "cmd"], ["meta", "x"]] {
            #expect(throws: ToolError.self) { try KeyChord(keys: invalid) }
        }
    }

    @Test func menuMatching() throws {
        let chord = try KeyChord(keys: ["cmd", "shift", "h"])
        #expect(chord.matchesMenu(character: "H", modifiers: 1, enabled: true))
        #expect(!chord.matchesMenu(character: "h", modifiers: 9, enabled: true))
        #expect(!chord.matchesMenu(character: "H", modifiers: 1, enabled: false))
        #expect(!chord.matchesMenu(character: "h", modifiers: 0, enabled: true))
        #expect(!chord.matchesMenu(character: "x", modifiers: 1, enabled: true))
        let other = try KeyChord(keys: ["alt", "ctrl", "1"])
        #expect(other.matchesMenu(character: "1", modifiers: 14, enabled: true))
        #expect(!other.matchesMenu(character: "1", modifiers: 6, enabled: true))
        #expect(try MenuInput.match("Reset", titles: ["reset", "Reset"]) == 1)
        #expect(try MenuInput.match("RESET", titles: ["Reset", "Restart"]) == 0)
        #expect(throws: ToolError.self) { try MenuInput.match("Reset", titles: ["Reset", "Reset"]) }
        #expect(throws: ToolError.self) { try MenuInput.match("reset", titles: ["RESET", "Reset"]) }
        #expect(throws: ToolError.self) { try MenuInput.match("other", titles: ["Reset"]) }
    }

    @Test func unicodeBoundaries() {
        let text = String(repeating: "a", count: 19) + "🌱" + String(repeating: "你😀", count: 50)
        let chunks = Array(UnicodeChunks(text: text, paced: false))
        #expect(chunks.first?.count == 19)
        #expect(chunks.allSatisfy { $0.count <= 20 })
        #expect(chunks.map { String(decoding: $0, as: UTF16.self) }.joined() == text)
        #expect(Array(UnicodeChunks(text: "你🌱", paced: true)).map(\.count) == [1, 2])
        #expect(Array(UnicodeChunks(text: "", paced: false)).isEmpty)
    }

    @Test func windowAndTokenFocus() throws {
        try InputTarget.requireKeyboardFocus(window: 7, focusedWindow: 7, elementMatches: true, background: true)
        for background in [true, false] {
            for id: CGWindowID? in [nil, 0, 6, 7] {
                do {
                    try InputTarget.requireKeyboardFocus(window: 7, focusedWindow: id,
                                                         elementMatches: id != 7, background: background)
                    Issue.record("Accepted unverified window or changed element")
                } catch let e as ToolError {
                    #expect(e.code == (background ? "background_unavailable" : "timeout"))
                    #expect(e.completion == 1)
                }
            }
        }
    }

    @Test func screenshotTranslation() throws {
        let old = CGRect(x: 100, y: 100, width: 600, height: 400)
        let now = old.offsetBy(dx: -300, dy: 50)
        for frame in [old, CGRect(x: 130, y: 140, width: 80, height: 50)] {
            let image = PixelGeometry(frame: frame, imageSize: CGSize(width: 2 * frame.width, height: 2 * frame.height))
            let moved = try InputTarget.translated(image, captured: old, current: now)
            #expect(moved.toGlobal(20, 40) == CGPoint(x: frame.minX - 290, y: frame.minY + 70))
            for captured in [nil, old.insetBy(dx: 1, dy: 0)] {
                do {
                    _ = try InputTarget.translated(image, captured: captured, current: now)
                    Issue.record("Accepted ambiguous or resized frame")
                } catch let e as ToolError {
                    #expect(e.code == "stale_snapshot")
                    #expect(e.message.contains("get_window_state"))
                }
            }
        }
    }

    @Test func displaySelection() throws {
        let store = SnapshotStore()
        let frame = CGRect(x: 5, y: 10, width: 600, height: 400)
        let first = PixelGeometry(frame: frame, imageSize: frame.size)
        store.setDesktopGeometry(displayId: 1, first)
        store.setDesktopGeometry(displayId: 2, PixelGeometry(frame: frame.offsetBy(dx: 600, dy: 0), imageSize: frame.size))
        #expect(try store.desktopGeometry(for: 1).geometry == first)
        #expect(throws: ToolError.self) { try store.desktopGeometry(for: nil) }
        #expect(throws: ToolError.self) { try store.desktopGeometry(for: 3) }
    }

    @Test func acceptedWritesAreNeverReplayed() async throws {
        let ticket = try InputGuard.shared.begin()
        for route in ["ax-insert", "ax-value"] {
            for delayed in [true, false] {
                var reads = 0
                var attempts = [String]()
                let result = try await KeyboardInput.insert("a", ticket: ticket, secure: false, read: {
                    reads += 1
                    return delayed && reads >= 3 ? "ba" : "b"
                }, write: { _, _, via in
                    attempts.append(via)
                    return via == route
                })
                #expect(attempts == (route == "ax-insert" ? ["ax-insert"] : ["ax-insert", "ax-value"]))
                #expect(result?.structured?["via"] == .string(route))
                #expect(result?.structured?["effect"] == (delayed ? "confirmed" : "unverifiable"))
            }
        }
        let secure = try await KeyboardInput.insert("a", ticket: ticket, secure: true, read: {
            Issue.record("Read secure value")
            return nil
        }, write: { _, _, _ in true })
        #expect(secure?.structured?["effect"] == "unverifiable")
    }

    @Test func restoreOnlyWhileTargetOwnsFocus() {
        let window = WindowInfo(pid: 8, windowId: 11, appName: "", title: "", bounds: .zero,
                                layer: 0, isOnScreen: true, zIndex: 1, alpha: 1)
        #expect(InputTarget.mayRestore(frontmost: 8, focused: 11, target: window))
        #expect(!InputTarget.mayRestore(frontmost: 9, focused: 11, target: window))
        #expect(!InputTarget.mayRestore(frontmost: 8, focused: 12, target: window))
        #expect(!InputTarget.mayRestore(frontmost: 8, focused: nil, target: window))
    }

    @Test func emergencyStop() {
        var detector = EscapeDetector()
        detector.keyDown(53, at: 1, tag: 0, repeating: false)
        detector.keyDown(53, at: 1.1, tag: InputGuard.eventTag, repeating: false)
        detector.keyDown(53, at: 1.2, tag: 0, repeating: true)
        detector.keyDown(36, at: 1.3, tag: 0, repeating: false)
        detector.keyDown(53, at: 2.01, tag: 0, repeating: false)
        #expect(detector.generation == 0)
        detector.keyDown(53, at: 3.01, tag: 0, repeating: false)
        #expect(detector.generation == 1)
        #expect(detector.blockedUntil == 6.01)
        detector.keyDown(53, at: 6.5, tag: 0, repeating: false)
        detector.keyDown(53, at: 6.75, tag: 0, repeating: false)
        #expect(detector.generation == 2)
        #expect(detector.blockedUntil == 9.75)
    }

    @Test func dragSequence() {
        let path = DragPath(start: CGPoint(x: 10, y: 20), end: CGPoint(x: 40, y: -10),
                            button: .left, duration: 300, steps: 3)
        let samples = Array(path)
        #expect(samples.map(\.type) == [.leftMouseDown, .leftMouseDragged, .leftMouseDragged, .leftMouseDragged, .leftMouseUp])
        #expect(samples.map(\.offsetMs) == [0, 100, 200, 300, 300])
        #expect(samples.map(\.point) == [path.start, CGPoint(x: 20, y: 10), CGPoint(x: 30, y: 0), path.end, path.end])
        for button in [PointerButton.right, .middle] {
            let quick = DragPath(start: .zero, end: path.end, button: button, duration: 0, steps: 1)
            #expect(quick.map(\.type) == [button.events.down, button.events.drag, button.events.up])
        }
    }

    @Test func stepParsing() throws {
        let explicit = try RunSteps.Step(["tool": "press_key", "args": ["key": "a"]])
        let shorthand = try RunSteps.Step(["press_key": ["key": "a"]])
        #expect(explicit.name == shorthand.name)
        #expect(explicit.args.raw == shorthand.args.raw)
        let wait = try RunSteps.Step(["wait_for": ["text_absent": "loading"]])
        #expect(wait.args.json == ["expect": [["text_absent": "loading"]], "timeout_ms": 3000])
        let custom = try RunSteps.Step(["wait_for": ["focused": true, "element_token": "s00000001:3", "timeout_ms": 12]])
        #expect(custom.args.json == ["expect": [["focused": true, "element_token": "s00000001:3"]], "timeout_ms": 12])
        let expect = try RunSteps.Step(["expect": ["text_present": "hi"]])
        #expect(expect.args.json == ["expect": [["text_present": "hi"]], "timeout_ms": 0])
        let invalid: [JSONValue] = [
            ["run_steps": [:]], ["invoke_menu": [:]], ["get_window_state": [:]], ["expect": []],
            ["click": [:], "drag": [:]], ["tool": "click", "args": 3], ["wait_for": ["timeout_ms": -1]],
        ]
        for step in invalid { #expect(throws: ToolError.self) { try RunSteps.Step(step) } }
    }

    @Test func batchDefaultsAndObservation() async throws {
        let args = ToolArgs([
            "pid": 100, "window_id": 12, "delivery_mode": "foreground",
            "steps": [
                ["tool": "click", "args": ["x": 1, "y": 2]],
                ["press_key": ["key": "a", "pid": 99, "window_id": 42, "delivery_mode": "background"]],
                ["wait_for": ["text_present": "hi"]],
                ["expect": [["text_present": "hi"], ["text_absent": "bye"]]],
            ],
            "observe": ["query": "hi"],
        ])
        var calls: [(String, JSONValue)] = []
        let result = try await RunSteps.run(args) { name, args in
            calls.append((name, args.json))
            switch name {
            case "verify_state": return .ok("ok", structured: ["satisfied": true])
            case "get_window_state": return .ok("observed", structured: ["snapshot_id": "s00000001"])
            default: return inputResult("pid-events")
            }
        }
        #expect(!result.isError)
        #expect(result.structured?["completed"] == 4)
        #expect(result.text.hasSuffix("observed"))
        #expect(result.structured?["observation"]?["snapshot_id"] == "s00000001")
        #expect(result.structured?["steps"]?.arrayValue?.first?["via"] == "pid-events")
        #expect(result.structured?["steps"]?.arrayValue?.first?["effect"] == "unverifiable")
        try #require(calls.map(\.0) == ["click", "press_key", "verify_state", "verify_state", "get_window_state"])
        #expect(calls[0].1 == ["pid": 100, "window_id": 12, "delivery_mode": "foreground", "x": 1, "y": 2])
        #expect(calls[1].1 == ["pid": 99, "window_id": 42, "delivery_mode": "background", "key": "a"])
        #expect(calls[2].1["timeout_ms"] == 3000)
        #expect(calls[3].1["expect"]?.arrayValue?.count == 2)
        #expect(calls[4].1 == ["pid": 100, "window_id": 12, "since": "latest", "include_screenshot": false, "query": "hi"])
    }

    @Test func stopAndObserveOnFailure() async throws {
        let args = ToolArgs([
            "pid": 110, "window_id": 8, "steps": [["click": [:]], ["type_text": ["text": "hi"]], ["drag": [:]]],
            "observe": ["since": "s00000015", "include_screenshot": true],
        ])
        var calls = [String]()
        let result = try await RunSteps.run(args) { name, options in
            calls.append(name)
            if name == "type_text" { return .error("user_aborted", "stopped", completion: 2) }
            if name == "get_window_state" {
                #expect(options.raw["since"] == "s00000015")
                #expect(options.raw["include_screenshot"] == true)
                return .ok("obs", structured: ["snapshot_id": "s00000016"], images: [ToolImage(mimeType: "image/jpeg", data: Data())])
            }
            return inputResult("ax-press")
        }
        #expect(calls == ["click", "type_text", "get_window_state"])
        #expect(result.isError)
        #expect(result.errorCode == "user_aborted")
        #expect(result.completion == 2)
        #expect(result.structured?["failed_at"] == 1)
        #expect(result.structured?["completed"] == 1)
        #expect(result.structured?["steps"]?.arrayValue?.last?["error_code"] == "user_aborted")
        #expect(result.structured?["observation"]?["snapshot_id"] == "s00000016")
        #expect(result.images.count == 1)
    }

    @Test func checkFailureStopsBatch() async throws {
        for check in ["wait_for", "expect"] {
            let args = ToolArgs(["steps": [.object([check: ["text_present": "hi"]]), ["click": [:]]]])
            var calls: [String] = []
            let result = try await RunSteps.run(args) { name, _ in
                calls.append(name)
                return .ok("unsatisfied", structured: ["satisfied": false])
            }
            #expect(calls == ["verify_state"])
            #expect(result.errorCode == "timeout")
            #expect(result.structured?["failed_at"] == 0)
        }
    }

    @Test func foregroundFallback() async throws {
        let batch = ToolArgs(["foreground_fallback": true, "steps": [["click": [:]], ["drag": [:]]]])
        var modes: [String] = []
        let result = try await RunSteps.run(batch) { name, options in
            let mode = options.raw["delivery_mode"]?.stringValue ?? "background"
            modes.append(mode)
            if mode == "foreground", name == "click" { return inputResult("hid-events") }
            return .error("background_unavailable", "refused")
        }
        #expect(modes == ["background", "foreground", "background", "foreground"])
        #expect(result.structured?["completed"] == 1)
        #expect(result.errorCode == "background_unavailable")
        #expect(result.structured?["steps"]?.arrayValue?.first?["via"] == "hid-events")
        for (args, code, completion) in [
            (batch, "background_unavailable", 2), (batch, "stale_element", 1),
            (batch.merging(["delivery_mode": "foreground"]), "background_unavailable", 1),
            (batch.merging(["foreground_fallback": false], overwrite: true), "background_unavailable", 1),
        ] {
            var count = 0
            let failure = try await RunSteps.run(args) { _, _ in
                count += 1
                return .error(code, "failed", completion: completion)
            }
            #expect(count == 1)
            #expect(failure.errorCode == code)
            #expect(failure.completion == completion)
        }
    }

    @Test func invalidTokenAndIDsAreRefusedWithoutInput() async {
        let batch = ToolArgs(["steps": [["click": ["element_token": "bad"]], ["move_cursor": [:]]]])
        let result = await ToolRegistry.invoke("run_steps", batch)
        #expect(result.errorCode == "invalid_element_token")
        #expect(result.structured?["steps"]?.arrayValue?.count == 1)
        #expect(result.completion == 1)
        let oversized = ToolArgs(["steps": [["click": ["pid": .int(Int.max), "window_id": 1]]]])
        let invalid = await ToolRegistry.invoke("run_steps", oversized)
        #expect(invalid.errorCode == "invalid_arguments")
        let badDisplay = ToolArgs(["target": ["kind": "desktop", "display_id": -1]])
        let desktop = await ToolRegistry.invoke("click", badDisplay)
        #expect(desktop.errorCode == "invalid_arguments")
    }

    @Test func stopAfterDeliveryPreservesCompletedStep() async throws {
        let task = Task {
            let args = ToolArgs(["steps": [["click": [:]], ["drag": [:]]]])
            return try await RunSteps.run(args) { name, _ in
                #expect(name == "click")
                withUnsafeCurrentTask { $0?.cancel() }
                return inputResult("hid-events")
            }
        }
        let result = try await task.value
        #expect(result.errorCode == "user_aborted")
        #expect(result.structured?["completed"] == 1)
        #expect(result.structured?["failed_at"] == 1)
        let first = result.structured?["steps"]?.arrayValue?.first
        #expect(first?["ok"] == true)
        #expect(first?["via"] == "hid-events")
        #expect(first?["effect"] == "unverifiable")
    }

    @Test func stopAfterLastCheckKeepsSuccess() async throws {
        let task = Task {
            try await RunSteps.run(ToolArgs(["steps": [["expect": ["text_present": "x"]]]])) { _, _ in
                withUnsafeCurrentTask { $0?.cancel() }
                return .ok("ok", structured: ["satisfied": true])
            }
        }
        let result = try await task.value
        #expect(!result.isError)
        #expect(result.structured?["completed"] == 1)
    }

    @Test func partialTypingIsNotRetried() async throws {
        let args = ToolArgs(["foreground_fallback": true, "steps": [["type_text": ["text": "abc"]]]])
        var calls = 0
        let result = try await RunSteps.run(args) { _, _ in
            calls += 1
            return .error("background_unavailable", "Focus changed", structured: inputResult("pid-events").structured,
                          completion: 2)
        }
        #expect(calls == 1)
        #expect(result.completion == 2)
        #expect(result.structured?["steps"]?.arrayValue?.first?["via"] == "pid-events")
    }

    @Test func cancelledBatchDoesNotRetryOrAdvance() async throws {
        let task = Task {
            let args = ToolArgs(["steps": [["click": [:]], ["drag": [:]]], "foreground_fallback": true])
            var calls: [String] = []
            let result = try await RunSteps.run(args) { name, _ in
                calls.append(name)
                withUnsafeCurrentTask { $0?.cancel() }
                return .error("background_unavailable", "refused")
            }
            return (result, calls)
        }
        let (result, calls) = try await task.value
        #expect(calls == ["click"])
        #expect(result.errorCode == "user_aborted")
        #expect(result.structured?["failed_at"] == 0)
        #expect(result.completion == 1)
    }

    @Test func missingVerifierStillObservesFirstWindow() async throws {
        let args = ToolArgs([
            "steps": [
                ["click": ["target": ["kind": "window", "pid": 221, "window_id": 72]]],
                ["wait_for": ["text_present": "ok"]], ["drag": [:]],
            ],
            "observe": [:],
        ])
        var calls: [String] = []
        let result = try await RunSteps.run(args) { name, options in
            calls.append(name)
            if name == "click" { return inputResult("ax-press") }
            #expect(options.raw["pid"] == 221)
            #expect(options.raw["window_id"] == 72)
            return .error("unknown_tool", "missing \(name)")
        }
        #expect(calls == ["click", "verify_state", "get_window_state"])
        #expect(result.structured?["observation"]?["error_code"] == "unknown_tool")
        #expect(result.errorCode == "unknown_tool")
        #expect(result.structured?["failed_at"] == 1)
        #expect(result.structured?["completed"] == 1)
    }

    @Test func selfAndInvalidArgumentsAreRejected() async {
        let selfTarget = ToolArgs(["pid": .int(Int(ProcessInfo.processInfo.processIdentifier)), "window_id": 1])
        let rejected = await ToolRegistry.invoke("press_key", selfTarget.merging(["key": "space"]))
        #expect(rejected.errorCode == "self_target")
        #expect(rejected.completion == 1)
        for args: ToolArgs in [ToolArgs(["count": 0]), ToolArgs(["count": 4]),
                               ToolArgs(["button": "wrong"]), ToolArgs(["action": "wrong"])] {
            let result = await ToolRegistry.invoke("click", args)
            #expect(result.errorCode == "invalid_arguments")
            #expect(result.completion == 1)
        }
    }
}
