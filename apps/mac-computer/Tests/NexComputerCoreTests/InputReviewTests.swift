import ApplicationServices
import Carbon.HIToolbox
import CoreGraphics
import Foundation
import Testing
@testable import NexComputerCore

struct InputReviewTests {
    // MARK: - #1 Protected NexBot processes & desktop guards

    @Test func protectedPIDSetCoversSelfAncestorsAndNexBotBundles() throws {
        let parents: [pid_t: pid_t] = [
            500: 400, // nex-computer -> node
            400: 300, // node -> NexBot.app
            300: 1,   // NexBot.app -> launchd (must be excluded)
        ]
        let running: [(pid: pid_t, bundleId: String?)] = [
            (600, "cn.nexorai.nexbot"),
            (601, "cn.nexorai.nexbot.computer"),
            (602, "CN.NEXORAI.NEXBOT.Helper"),
            (700, "com.apple.Safari"),
            (701, "cn.nexorai.other"),
            (702, nil),
            (703, "cn.nexorai.nexbot.computer.fixture"),
            (1, "cn.nexorai.nexbot.fakeinit"),
        ]
        let protected = Apps.protectedPIDs(selfPID: 500, parentOf: { parents[$0] }, runningApps: running)
        #expect(protected == Set<pid_t>([500, 400, 300, 600, 601, 602]))
        #expect(!protected.contains(1))
        #expect(!protected.contains(700))
        #expect(!protected.contains(701))
        #expect(!protected.contains(702))
        #expect(!protected.contains(703))

        // Cycle in parent table terminates cleanly.
        let cyclic = Apps.protectedPIDs(
            selfPID: 50,
            parentOf: { $0 == 50 ? 60 : ($0 == 60 ? 50 : nil) },
            runningApps: []
        )
        #expect(cyclic == Set<pid_t>([50, 60]))

        // Real sysctl parent lookup matches getppid(), and ancestor chain is protected.
        let selfPID = ProcessInfo.processInfo.processIdentifier
        let ppid = getppid()
        #expect(Apps.parentPID(of: selfPID) == ppid)
        if ppid > 1 {
            do {
                try Apps.assertNotSelf(ppid)
                Issue.record("Expected parent PID \(ppid) to be rejected with self_target")
            } catch let error as ToolError {
                #expect(error.code == "self_target")
            }
        }
        // launchd (pid 1) must not be treated as a protected target.
        try Apps.assertNotSelf(1)
    }

    @Test func desktopGuardsRejectProtectedPointerAndKeyboardTargets() throws {
        let protected: Set<pid_t> = [300, 400, 500]

        // Pointer: safe window and hit element.
        try InputTarget.checkDesktopPointer(topWindowPID: 900, hitElementPID: 900, protectedPIDs: protected)
        try InputTarget.checkDesktopPointer(topWindowPID: nil, hitElementPID: nil, protectedPIDs: protected)

        // Pointer: protected top window.
        do {
            try InputTarget.checkDesktopPointer(topWindowPID: 300, hitElementPID: 900, protectedPIDs: protected)
            Issue.record("Expected protected top window to be rejected")
        } catch let error as ToolError {
            #expect(error.code == "self_target")
        }

        // Pointer: protected AX hit element (e.g. under a click-through overlay).
        do {
            try InputTarget.checkDesktopPointer(topWindowPID: 900, hitElementPID: 400, protectedPIDs: protected)
            Issue.record("Expected protected hit element to be rejected")
        } catch let error as ToolError {
            #expect(error.code == "self_target")
        }

        // Keyboard: safe frontmost & focused element.
        try InputTarget.checkDesktopKeyboard(frontmostPID: 900, focusedElementPID: 900, protectedPIDs: protected)

        // Keyboard: protected frontmost app.
        do {
            try InputTarget.checkDesktopKeyboard(frontmostPID: 300, focusedElementPID: nil, protectedPIDs: protected)
            Issue.record("Expected protected frontmost app to be rejected")
        } catch let error as ToolError {
            #expect(error.code == "self_target")
        }

        // Keyboard: protected focused element even when another app is frontmost.
        do {
            try InputTarget.checkDesktopKeyboard(frontmostPID: 900, focusedElementPID: 500, protectedPIDs: protected)
            Issue.record("Expected protected focused element to be rejected")
        } catch let error as ToolError {
            #expect(error.code == "self_target")
        }
    }

    // MARK: - #2 run_steps outer target merging and conflicts

    @Test func runStepsMergesOuterTargetFieldsAndRejectsConflicts() throws {
        // Explicit {tool, args} merges all five outer target fields.
        let explicit = try RunSteps.Step([
            "tool": "click",
            "pid": 100,
            "window_id": 12,
            "target": ["kind": "window", "pid": 100, "window_id": 12],
            "element_token": "s00000001:3",
            "delivery_mode": "foreground",
            "args": ["x": 10, "y": 20],
        ])
        #expect(explicit.name == "click")
        #expect(explicit.args.raw["pid"] == 100)
        #expect(explicit.args.raw["window_id"] == 12)
        #expect(explicit.args.raw["target"] == ["kind": "window", "pid": 100, "window_id": 12])
        #expect(explicit.args.raw["element_token"] == "s00000001:3")
        #expect(explicit.args.raw["delivery_mode"] == "foreground")

        // Shorthand action merges outer target fields.
        let shorthand = try RunSteps.Step([
            "press_key": ["key": "a"],
            "pid": 200,
            "window_id": 34,
            "delivery_mode": "background",
        ])
        #expect(shorthand.name == "press_key")
        #expect(shorthand.args.raw["pid"] == 200)
        #expect(shorthand.args.raw["window_id"] == 34)
        #expect(shorthand.args.raw["delivery_mode"] == "background")

        // Equal values in both outer and args are accepted (including integral double).
        let duplicateEqual = try RunSteps.Step([
            "tool": "press_key",
            "pid": 200,
            "delivery_mode": "background",
            "args": ["key": "a", "pid": .double(200.0), "delivery_mode": "background"],
        ])
        #expect(duplicateEqual.args.raw["pid"]?.intValue == 200)

        // wait_for / expect accept outer target fields.
        let waitWithOuter = try RunSteps.Step([
            "wait_for": ["text_present": "done"],
            "pid": 300,
            "window_id": 56,
        ])
        #expect(waitWithOuter.args.raw["pid"] == 300)
        #expect(waitWithOuter.args.raw["window_id"] == 56)

        // Conflicting outer vs args values for each of the five target fields throw ToolError.invalid.
        let conflicts: [JSONValue] = [
            ["tool": "press_key", "pid": 100, "args": ["key": "a", "pid": 200]],
            ["tool": "press_key", "window_id": 10, "args": ["key": "a", "window_id": 20]],
            ["tool": "click", "element_token": "s00000001:1", "args": ["element_token": "s00000001:2"]],
            ["tool": "press_key", "delivery_mode": "background", "args": ["key": "a", "delivery_mode": "foreground"]],
            [
                "tool": "click",
                "target": ["kind": "window", "pid": 100, "window_id": 10],
                "args": ["target": ["kind": "window", "pid": 100, "window_id": 20]],
            ],
            ["press_key": ["key": "a", "pid": 200], "pid": 100],
            ["wait_for": ["focused": true, "element_token": "s00000001:1"], "element_token": "s00000001:2"],
        ]
        for bad in conflicts {
            do {
                _ = try RunSteps.Step(bad)
                Issue.record("Expected conflict to throw invalid_arguments for \(bad)")
            } catch let error as ToolError {
                #expect(error.code == "invalid_arguments")
            }
        }
    }

    @Test func runStepsOuterTargetOverridesBatchDefaultWindow() async throws {
        // Reproduces Review #2: batch default is B (200, 22), step outer specifies A (100, 11).
        let args = ToolArgs([
            "pid": 200,
            "window_id": 22,
            "steps": [
                ["tool": "press_key", "pid": 100, "window_id": 11, "args": ["key": "a"]],
                ["click": ["x": 5, "y": 6], "target": ["kind": "window", "pid": 300, "window_id": 33]],
            ],
        ])
        var calls: [(String, JSONValue)] = []
        let result = try await RunSteps.run(args) { name, options in
            calls.append((name, options.json))
            return inputResult("pid-events")
        }
        #expect(!result.isError)
        try #require(calls.count == 2)
        #expect(calls[0].1["pid"] == 100)
        #expect(calls[0].1["window_id"] == 11)
        // Step 1 uses target object; batch default pid/window_id must NOT be injected to conflict with it.
        #expect(calls[1].1["target"] == ["kind": "window", "pid": 300, "window_id": 33])
        #expect(calls[1].1["pid"] == nil)
        #expect(calls[1].1["window_id"] == nil)
    }

    @Test func conflictingTopLevelAndTargetObjectRejected() {
        let cases: [ToolArgs] = [
            ToolArgs(["pid": 100, "window_id": 10, "target": ["kind": "window", "pid": 200, "window_id": 10]]),
            ToolArgs(["pid": 100, "window_id": 10, "target": ["kind": "window", "pid": 100, "window_id": 20]]),
            ToolArgs(["pid": 100, "window_id": 10, "scope": "desktop"]),
            ToolArgs(["scope": "desktop", "target": ["kind": "window", "pid": 100, "window_id": 10]]),
        ]
        for args in cases {
            do {
                try args.checkInputIDs()
                Issue.record("Expected checkInputIDs to reject \(args.json)")
            } catch let error as ToolError {
                #expect(error.code == "invalid_arguments")
            } catch {
                Issue.record("Unexpected error: \(error)")
            }
        }
    }

    // MARK: - #6 Unknown window ownership

    @Test func unknownWindowOwnershipIsNeverAccepted() {
        // Window ID 0 with no AXWindow match and empty/unconfirmed parent chain -> .unknown (NOT .owned).
        #expect(InputTarget.evaluateOwnership(
            targetPID: 100, targetWindowID: 42, nodePID: 100,
            windowNodeID: 0, windowNodeMatchesTarget: false,
            selfWindowID: 0, selfMatchesTarget: false,
            ancestors: [
                .init(windowID: 0, matchesTargetWindow: false, isApplication: false),
                .init(windowID: 0, matchesTargetWindow: false, isApplication: true),
            ]
        ) == .unknown)

        // Matching windowNodeID -> .owned.
        #expect(InputTarget.evaluateOwnership(
            targetPID: 100, targetWindowID: 42, nodePID: 100,
            windowNodeID: 42, windowNodeMatchesTarget: false,
            selfWindowID: 0, selfMatchesTarget: false,
            ancestors: []
        ) == .owned)

        // Different non-zero windowNodeID -> .otherWindow.
        #expect(InputTarget.evaluateOwnership(
            targetPID: 100, targetWindowID: 42, nodePID: 100,
            windowNodeID: 99, windowNodeMatchesTarget: false,
            selfWindowID: 0, selfMatchesTarget: false,
            ancestors: []
        ) == .otherWindow)

        // Window ID 0, confirmed via AX parent chain reaching target AXWindow element -> .owned.
        #expect(InputTarget.evaluateOwnership(
            targetPID: 100, targetWindowID: 42, nodePID: 100,
            windowNodeID: nil, windowNodeMatchesTarget: false,
            selfWindowID: 0, selfMatchesTarget: false,
            ancestors: [
                .init(windowID: 0, matchesTargetWindow: false, isApplication: false),
                .init(windowID: 0, matchesTargetWindow: true, isApplication: false),
            ]
        ) == .owned)

        // Window ID 0, confirmed via ancestor reporting target window ID -> .owned.
        #expect(InputTarget.evaluateOwnership(
            targetPID: 100, targetWindowID: 42, nodePID: 100,
            windowNodeID: nil, windowNodeMatchesTarget: false,
            selfWindowID: 0, selfMatchesTarget: false,
            ancestors: [
                .init(windowID: 42, matchesTargetWindow: false, isApplication: false),
            ]
        ) == .owned)

        // Window ID 0, ancestor belongs to another window -> .otherWindow.
        #expect(InputTarget.evaluateOwnership(
            targetPID: 100, targetWindowID: 42, nodePID: 100,
            windowNodeID: nil, windowNodeMatchesTarget: false,
            selfWindowID: 0, selfMatchesTarget: false,
            ancestors: [
                .init(windowID: 77, matchesTargetWindow: false, isApplication: false),
            ]
        ) == .otherWindow)

        // Different PID -> .otherWindow.
        #expect(InputTarget.evaluateOwnership(
            targetPID: 100, targetWindowID: 42, nodePID: 101,
            windowNodeID: 42, windowNodeMatchesTarget: true,
            selfWindowID: 42, selfMatchesTarget: true,
            ancestors: []
        ) == .otherWindow)
    }

    // MARK: - #7 Strict explicit action semantics

    @Test func explicitActionRejectsIncompatibleParametersAndUnsupportedActions() async throws {
        // Incompatible argument combinations rejected before any target or pixel fallback.
        let invalidCases: [(ToolArgs, PointerInput.ClickKind)] = [
            (ToolArgs(["action": "press", "pid": 100, "window_id": 12]), .click), // missing element_token
            (ToolArgs(["action": "press", "element_token": "s00000001:1", "delivery_mode": "foreground"]), .click),
            (ToolArgs(["action": "press", "element_token": "s00000001:1", "modifiers": ["cmd"]]), .click),
            (ToolArgs(["action": "press", "element_token": "s00000001:1", "scope": "desktop"]), .click),
            (ToolArgs(["action": "press", "element_token": "s00000001:1", "button": "right"]), .click),
            (ToolArgs(["action": "press", "element_token": "s00000001:1", "count": 2]), .click),
            (ToolArgs(["action": "press", "element_token": "s00000001:1", "x": 10, "y": 20]), .click),
            (ToolArgs(["action": "press", "element_token": "s00000001:1", "from_zoom": true]), .click),
            (ToolArgs(["action": "cancel", "element_token": "s00000001:1"]), .double),
            (ToolArgs(["action": "cancel", "element_token": "s00000001:1"]), .right),
        ]
        for (args, kind) in invalidCases {
            let toolName: String
            switch kind {
            case .click: toolName = "click"
            case .double: toolName = "double_click"
            case .right: toolName = "right_click"
            }
            let res = await ToolRegistry.invoke(toolName, args)
            #expect(res.isError)
            #expect(res.errorCode == "invalid_arguments")
            #expect(res.completion == 1)
        }

        // Valid combination passes validation.
        let valid = try PointerInput.validateExplicitAction(
            ToolArgs(["action": "cancel", "element_token": "s00000001:1"]),
            kind: .click, button: .left, count: 1, flags: []
        )
        #expect(valid == "cancel")

        // Unsupported action fails with action_unsupported and NEVER falls back to pixel click.
        var performed = false
        do {
            _ = try PointerInput.performExplicitAction("cancel", supportedActions: [kAXPressAction]) { _ in
                performed = true
                return inputResult("ax-cancel")
            }
            Issue.record("Expected unsupported action to throw")
        } catch let error as ToolError {
            #expect(error.code == "action_unsupported")
            #expect(error.completion == 1)
            #expect(!performed)
        }

        // Listed action that element rejects (returns nil) ALSO throws action_unsupported, no fallback.
        do {
            _ = try PointerInput.performExplicitAction("cancel", supportedActions: [kAXCancelAction]) { _ in nil }
            Issue.record("Expected rejected action to throw")
        } catch let error as ToolError {
            #expect(error.code == "action_unsupported")
            #expect(error.completion == 1)
        }

        // Supported action succeeding returns the AX result directly.
        let ok = try PointerInput.performExplicitAction("cancel", supportedActions: [kAXCancelAction]) { action in
            #expect(action == kAXCancelAction)
            return inputResult("ax-cancel")
        }
        #expect(!ok.isError)
        #expect(ok.structured?["via"] == "ax-cancel")
    }

    // MARK: - #8 focusTextField confirmation & restore

    @Test func focusTextFieldConfirmsWithinBudgetAndRestoresOnFailure() async throws {
        let guardInst = InputGuard(ensureTap: { true })
        let ticket = try guardInst.begin()

        // 1. Already focused -> no-op, never writes AXFocused.
        var setCalls = 0
        let noop = try await PointerInput.focusTextField(
            alreadyFocused: { true },
            setFocused: { setCalls += 1; return true },
            isFocusedNow: { true },
            canRestore: { true },
            restorePrevious: { false },
            ticket: ticket
        )
        #expect(noop == nil)
        #expect(setCalls == 0)

        // 2. AXFocused write rejected -> immediate background_unavailable, no polling.
        do {
            _ = try await PointerInput.focusTextField(
                alreadyFocused: { false },
                setFocused: { false },
                isFocusedNow: { false },
                canRestore: { false },
                restorePrevious: { false },
                ticket: ticket,
                timeoutMs: 300
            )
            Issue.record("Expected background_unavailable when setFocused returns false")
        } catch let error as ToolError {
            #expect(error.code == "background_unavailable")
            #expect(error.completion == 1)
        }

        // 3. Delayed confirmation within <=300ms succeeds and returns restore handle.
        var polls = 0
        var restored = false
        let handle = try await PointerInput.focusTextField(
            alreadyFocused: { false },
            setFocused: { true },
            isFocusedNow: {
                polls += 1
                return polls >= 3
            },
            canRestore: { true },
            restorePrevious: { restored = true; return true },
            ticket: ticket,
            timeoutMs: 300,
            pollIntervalMs: 10
        )
        #expect(handle != nil)
        #expect(polls == 3)
        // Simulate subsequent delivery failure while user has NOT manually switched focus.
        #expect(handle?.restoreIfUnchanged() == true)
        #expect(restored)

        // 4. Subsequent delivery failure when user HAS switched focus must NOT restore previous field.
        var userSwitchedRestoreCalls = 0
        let handleUserSwitched = try await PointerInput.focusTextField(
            alreadyFocused: { false },
            setFocused: { true },
            isFocusedNow: { true },
            canRestore: { false },
            restorePrevious: { userSwitchedRestoreCalls += 1; return true },
            ticket: ticket
        )
        #expect(handleUserSwitched?.restoreIfUnchanged() == false)
        #expect(userSwitchedRestoreCalls == 0)

        // 5. Never confirms focus within timeout -> background_unavailable (and clamped <= 300ms).
        let start = ProcessInfo.processInfo.systemUptime
        do {
            _ = try await PointerInput.focusTextField(
                alreadyFocused: { false },
                setFocused: { true },
                isFocusedNow: { false },
                canRestore: { false },
                restorePrevious: { false },
                ticket: ticket,
                timeoutMs: 60,
                pollIntervalMs: 15
            )
            Issue.record("Expected background_unavailable when focus never arrives")
        } catch let error as ToolError {
            #expect(error.code == "background_unavailable")
            #expect(error.completion == 1)
            let elapsedMs = (ProcessInfo.processInfo.systemUptime - start) * 1000
            #expect(elapsedMs < 350)
        }

        // 6. Batch stops immediately when click fails focus confirmation so following type_text never runs.
        var executedTools: [String] = []
        let batchResult = try await RunSteps.run(ToolArgs([
            "pid": 100, "window_id": 12,
            "steps": [["click": ["x": 10, "y": 20]], ["type_text": ["text": "should not type"]]],
        ])) { name, _ in
            executedTools.append(name)
            return .error("background_unavailable", "Could not confirm keyboard focus moved to the target text field")
        }
        #expect(executedTools == ["click"])
        #expect(batchResult.isError)
        #expect(batchResult.errorCode == "background_unavailable")
        #expect(batchResult.completion == 1)
    }

    // MARK: - #19 Foreground activation & focus_restored reporting

    @Test func foregroundRestoreCoversUnraisedWindowAndReportsFailure() async throws {
        let targetWindow = WindowInfo(
            pid: 20, windowId: 202, appName: "B", title: "B2",
            bounds: .zero, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
        )

        // Cross-app switch caused by us: B became frontmost, B2 failed to raise (B1=201 or nil is focused) -> MUST restore A.
        #expect(InputTarget.restoreDecision(
            previousPID: 10, previousWindowID: 101, previousTerminated: false,
            frontmostPID: 20, focusedWindowID: 201, target: targetWindow, appActivatedByUs: true
        ) == .restoreApp)
        #expect(InputTarget.restoreDecision(
            previousPID: 10, previousWindowID: 101, previousTerminated: false,
            frontmostPID: 20, focusedWindowID: nil, target: targetWindow, appActivatedByUs: true
        ) == .restoreApp)

        // Not activated by us yet -> do not restore.
        #expect(InputTarget.restoreDecision(
            previousPID: 10, previousWindowID: 101, previousTerminated: false,
            frontmostPID: 20, focusedWindowID: 201, target: targetWindow, appActivatedByUs: false
        ) == .none)

        // User switched to a third app C (pid 30) -> do not steal focus.
        #expect(InputTarget.restoreDecision(
            previousPID: 10, previousWindowID: 101, previousTerminated: false,
            frontmostPID: 30, focusedWindowID: 301, target: targetWindow, appActivatedByUs: true
        ) == .none)

        // Same-app window switch: only restore when target window still holds focus.
        #expect(InputTarget.restoreDecision(
            previousPID: 20, previousWindowID: 201, previousTerminated: false,
            frontmostPID: 20, focusedWindowID: 202, target: targetWindow, appActivatedByUs: false
        ) == .restoreWindow)
        #expect(InputTarget.restoreDecision(
            previousPID: 20, previousWindowID: 201, previousTerminated: false,
            frontmostPID: 20, focusedWindowID: 203, target: targetWindow, appActivatedByUs: false
        ) == .none)

        // Exception path: activation times out and restore succeeds -> original error without focus_restored:false.
        var restoreCount = 0
        do {
            _ = try await InputTarget.deliverWithRestore(
                activate: { throw ToolError("timeout", "Target window did not become frontmost within 800 ms") },
                action: { inputResult("hid-events") },
                restore: { restoreCount += 1; return true }
            )
            Issue.record("Expected timeout error")
        } catch let error as ToolError {
            #expect(restoreCount == 1)
            #expect(error.code == "timeout")
            #expect(error.structured?["focus_restored"] == nil)
        }

        // Exception path: action fails (completion 2) AND restore fails -> focus_restored:false preserved on error.
        do {
            _ = try await InputTarget.deliverWithRestore(
                activate: {},
                action: {
                    throw ToolError("user_aborted", "stopped", structured: ["via": "hid-events"], completion: 2)
                },
                restore: { false }
            )
            Issue.record("Expected user_aborted error")
        } catch let error as ToolError {
            #expect(error.code == "user_aborted")
            #expect(error.completion == 2)
            #expect(error.structured?["via"] == "hid-events")
            #expect(error.structured?["focus_restored"] == false)
        }

        // Success path: restore fails -> timeout + completion 2 + focus_restored:false.
        do {
            _ = try await InputTarget.deliverWithRestore(
                activate: {},
                action: { inputResult("hid-events") },
                restore: { false }
            )
            Issue.record("Expected restore failure error")
        } catch let error as ToolError {
            #expect(error.code == "timeout")
            #expect(error.completion == 2)
            #expect(error.structured?["via"] == "hid-events")
            #expect(error.structured?["focus_restored"] == false)
        }
    }

    // MARK: - #20 Double-Esc emergency stop retry, permissions & unified exit

    @Test func emergencyStopRetriesAndAnnotatesWriteResults() async throws {
        var installAttempts = 0
        var tapAvailable = false
        let guardInst = InputGuard {
            installAttempts += 1
            return tapAvailable
        }

        // Reading emergencyStopAvailable retries tap installation.
        #expect(!guardInst.emergencyStopAvailable)
        #expect(installAttempts == 1)

        // begin() retries installation and allows write execution while flagging unavailability.
        let degradedResult = try await ActTools.executeWrite(guard: guardInst, args: ToolArgs()) { _ in
            inputResult("pid-events")
        }
        #expect(installAttempts == 2)
        #expect(!degradedResult.isError)
        #expect(degradedResult.structured?["via"] == "pid-events")
        #expect(degradedResult.structured?["emergency_stop_available"] == false)

        // Thrown ToolError on write path also carries emergency_stop_available:false.
        do {
            _ = try await ActTools.executeWrite(guard: guardInst, args: ToolArgs()) { _ in
                throw ToolError("background_unavailable", "refused")
            }
            Issue.record("Expected ToolError")
        } catch let error as ToolError {
            #expect(error.code == "background_unavailable")
            #expect(error.structured?["emergency_stop_available"] == false)
        }

        // Once permission is granted, reinstall succeeds and writes no longer carry emergency_stop_available:false.
        tapAvailable = true
        #expect(guardInst.emergencyStopAvailable)
        let normalResult = try await ActTools.executeWrite(guard: guardInst, args: ToolArgs()) { _ in
            inputResult("ax-press")
        }
        #expect(normalResult.structured?["via"] == "ax-press")
        #expect(normalResult.structured?["emergency_stop_available"] == nil)

        // Double-Esc invalidates an existing ticket.
        let ticket = try guardInst.begin()
        let now = ProcessInfo.processInfo.systemUptime
        guardInst.recordKeyDown(Int64(kVK_Escape), at: now)
        guardInst.recordKeyDown(Int64(kVK_Escape), at: now + 0.1)
        do {
            try ticket.check()
            Issue.record("Expected ticket to abort after double-Esc")
        } catch let error as ToolError {
            #expect(error.code == "user_aborted")
        }

        // PermissionStatus exposes emergencyStopAvailable.
        let permFalse = PermissionStatus(accessibility: true, screenRecording: true, screenRecordingCapturable: true)
        #expect(!permFalse.emergencyStopAvailable)
        let permTrue = PermissionStatus(
            accessibility: true, screenRecording: true, screenRecordingCapturable: true,
            emergencyStopAvailable: true
        )
        #expect(permTrue.emergencyStopAvailable)
    }

    // MARK: - #21 run_steps completion=2 after prior write side effect

    @Test func runStepsSetsCompletion2WhenFailureFollowsWriteSideEffect() async throws {
        // 1. Write succeeds, then expect fails with completion=1 -> top-level completion MUST be 2.
        let expectTimeout = try await RunSteps.run(ToolArgs([
            "pid": 100, "window_id": 12,
            "steps": [["click": [:]], ["expect": ["text_present": "done"]]],
        ])) { name, _ in
            if name == "click" { return inputResult("ax-press") }
            return .ok("unsatisfied", structured: ["satisfied": false])
        }
        #expect(expectTimeout.isError)
        #expect(expectTimeout.errorCode == "timeout")
        #expect(expectTimeout.completion == 2)
        #expect(expectTimeout.structured?["completed"] == 1)
        #expect(expectTimeout.structured?["failed_at"] == 1)
        #expect(expectTimeout.structured?["steps"]?.arrayValue?.count == 2)

        // 2. Write succeeds, then next write fails with completion=1 -> top-level completion MUST be 2.
        let secondWriteFail = try await RunSteps.run(ToolArgs([
            "pid": 100, "window_id": 12,
            "steps": [["click": [:]], ["type_text": ["text": "hello"]]],
        ])) { name, _ in
            if name == "click" { return inputResult("pid-events") }
            return .error("background_unavailable", "refused", completion: 1)
        }
        #expect(secondWriteFail.isError)
        #expect(secondWriteFail.completion == 2)
        #expect(secondWriteFail.structured?["completed"] == 1)
        #expect(secondWriteFail.structured?["failed_at"] == 1)

        // 3. Write succeeds, then task is cancelled before step 1 -> top-level completion MUST be 2.
        let cancelTask = Task {
            try await RunSteps.run(ToolArgs([
                "pid": 100, "window_id": 12,
                "steps": [["click": [:]], ["drag": [:]]],
            ])) { name, _ in
                #expect(name == "click")
                withUnsafeCurrentTask { $0?.cancel() }
                return inputResult("hid-events")
            }
        }
        let cancelled = try await cancelTask.value
        #expect(cancelled.isError)
        #expect(cancelled.errorCode == "user_aborted")
        #expect(cancelled.completion == 2)
        #expect(cancelled.structured?["completed"] == 1)
        #expect(cancelled.structured?["failed_at"] == 1)

        // 4. Read-only check succeeds, then write fails with completion=1 -> NO side effect -> completion stays 1.
        let checkOnlyBeforeFailure = try await RunSteps.run(ToolArgs([
            "pid": 100, "window_id": 12,
            "steps": [["expect": ["text_present": "ready"]], ["click": [:]]],
        ])) { name, _ in
            if name == "verify_state" { return .ok("ok", structured: ["satisfied": true]) }
            return .error("stale_element", "gone", completion: 1)
        }
        #expect(checkOnlyBeforeFailure.isError)
        #expect(checkOnlyBeforeFailure.completion == 1)
        #expect(checkOnlyBeforeFailure.structured?["completed"] == 1)
        #expect(checkOnlyBeforeFailure.structured?["failed_at"] == 1)

        // 5. No-op action (via=="noop") produces no side effect -> subsequent failure keeps completion=1.
        let noopBeforeFailure = try await RunSteps.run(ToolArgs([
            "pid": 100, "window_id": 12,
            "steps": [["type_text": ["text": ""]], ["click": [:]]],
        ])) { name, _ in
            if name == "type_text" { return inputResult("noop", confirmed: true) }
            return .error("stale_element", "gone", completion: 1)
        }
        #expect(noopBeforeFailure.isError)
        #expect(noopBeforeFailure.completion == 1)
    }

    // MARK: - #22 run_steps final observation contract

    @Test func runStepsObservesLastWriteWindowAndReportsObservedOrError() async throws {
        // 1. No top-level pid/window_id: step 0 writes window A (101, 10), step 1 writes window B (202, 20)
        //    -> final observation targets B (last write window) and sets structured.observed.
        var observedOptions: JSONValue?
        let multiWindow = try await RunSteps.run(ToolArgs([
            "steps": [
                ["click": ["pid": 101, "window_id": 10, "x": 1, "y": 2]],
                ["press_key": ["pid": 202, "window_id": 20, "key": "return"]],
            ],
            "observe": [:],
        ])) { name, options in
            if name == "get_window_state" {
                observedOptions = options.json
                return .ok("obs B", structured: ["snapshot_id": "s00000002", "pid": 202, "window_id": 20])
            }
            return inputResult("pid-events")
        }
        #expect(!multiWindow.isError)
        #expect(observedOptions?["pid"] == 202)
        #expect(observedOptions?["window_id"] == 20)
        #expect(multiWindow.structured?["observed"] == ["pid": 202, "window_id": 20])
        #expect(multiWindow.structured?["observation_error"] == nil)

        // 2. Top-level pid/window_id given (100, 12): stays primary even when step 1 writes (202, 20).
        let pinned = try await RunSteps.run(ToolArgs([
            "pid": 100, "window_id": 12,
            "steps": [
                ["click": ["x": 1, "y": 2]],
                ["press_key": ["pid": 202, "window_id": 20, "key": "a"]],
            ],
            "observe": [:],
        ])) { name, options in
            if name == "get_window_state" {
                #expect(options.raw["pid"] == 100)
                #expect(options.raw["window_id"] == 12)
                return .ok("obs A", structured: ["snapshot_id": "s00000003", "pid": 100, "window_id": 12])
            }
            return inputResult("pid-events")
        }
        #expect(!pinned.isError)
        #expect(pinned.structured?["observed"] == ["pid": 100, "window_id": 12])

        // 3. Final observation fails while write steps succeeded -> top-level remains ok, no `observed`, sets `observation_error`.
        let obsFailed = try await RunSteps.run(ToolArgs([
            "pid": 100, "window_id": 12,
            "steps": [["click": [:]]],
            "observe": [:],
        ])) { name, _ in
            if name == "get_window_state" {
                return .error("window_id_not_found", "window closed")
            }
            return inputResult("ax-press")
        }
        #expect(!obsFailed.isError)
        #expect(obsFailed.completion == 1)
        #expect(obsFailed.structured?["observed"] == nil)
        #expect(obsFailed.structured?["observation_error"] == "window_id_not_found")

        // 4. Window step followed by desktop step -> observes last write step that resolved a window.
        let windowThenDesktop = try await RunSteps.run(ToolArgs([
            "steps": [
                ["click": ["pid": 101, "window_id": 10, "x": 1, "y": 2]],
                ["click": ["scope": "desktop", "x": 5, "y": 6]],
            ],
            "observe": [:],
        ])) { name, options in
            if name == "get_window_state" {
                #expect(options.raw["pid"] == 101)
                #expect(options.raw["window_id"] == 10)
                return .ok("obs A", structured: ["snapshot_id": "s00000004", "pid": 101, "window_id": 10])
            }
            return inputResult("pid-events")
        }
        #expect(!windowThenDesktop.isError)
        #expect(windowThenDesktop.structured?["observed"] == ["pid": 101, "window_id": 10])
        #expect(windowThenDesktop.structured?["observation_error"] == nil)
    }

    // MARK: - #24 KeyboardInput secure/uncertain value-read guard

    @Test func keyboardSkipsValueReadAndReadbackWhenSecurityCannotBeConfirmed() async throws {
        // Explicit non-secure text field with benign missing subrole -> allowed.
        #expect(KeyboardInput.classifyValueRead(
            snapshotIsSecure: false,
            roleError: .success, roleValue: "AXTextField" as NSString,
            subroleError: .attributeUnsupported, subroleValue: nil
        ) == .allowed)
        #expect(KeyboardInput.classifyValueRead(
            snapshotIsSecure: false,
            roleError: .success, roleValue: "AXTextField" as NSString,
            subroleError: .noValue, subroleValue: nil
        ) == .allowed)
        #expect(KeyboardInput.classifyValueRead(
            snapshotIsSecure: false,
            roleError: .success, roleValue: "AXTextField" as NSString,
            subroleError: .success, subroleValue: "AXSearchField" as NSString
        ) == .allowed)

        // Confirmed secure cases -> skipSecure.
        #expect(KeyboardInput.classifyValueRead(
            snapshotIsSecure: true,
            roleError: .success, roleValue: "AXTextField" as NSString,
            subroleError: .noValue, subroleValue: nil
        ) == .skipSecure)
        #expect(KeyboardInput.classifyValueRead(
            snapshotIsSecure: false,
            roleError: .success, roleValue: "AXSecureTextField" as NSString,
            subroleError: .noValue, subroleValue: nil
        ) == .skipSecure)
        #expect(KeyboardInput.classifyValueRead(
            snapshotIsSecure: false,
            roleError: .success, roleValue: "AXTextField" as NSString,
            subroleError: .success, subroleValue: "AXSecureTextField" as NSString
        ) == .skipSecure)

        // Subrole/role read failures (including .failure & .illegalArgument) -> skipUncertain.
        for err: AXError in [.failure, .illegalArgument, .cannotComplete, .invalidUIElement, .notImplemented, .apiDisabled] {
            #expect(KeyboardInput.classifyValueRead(
                snapshotIsSecure: false,
                roleError: .success, roleValue: "AXTextField" as NSString,
                subroleError: err, subroleValue: nil
            ) == .skipUncertain)
        }
        #expect(KeyboardInput.classifyValueRead(
            snapshotIsSecure: false,
            roleError: .failure, roleValue: nil,
            subroleError: .noValue, subroleValue: nil
        ) == .skipUncertain)
        #expect(KeyboardInput.classifyValueRead(
            snapshotIsSecure: false,
            roleError: .success, roleValue: "" as NSString,
            subroleError: .noValue, subroleValue: nil
        ) == .skipUncertain)

        // insert() skips reading current value and skips readback when secure/uncertain.
        let ticket = try InputGuard(ensureTap: { true }).begin()
        var readCalled = false
        var attemptedVias: [String] = []
        let uncertainInsert = try await KeyboardInput.insert(
            "secret", ticket: ticket, secure: true,
            read: { readCalled = true; return "old" },
            write: { _, _, via in
                attemptedVias.append(via)
                return via == "ax-insert"
            }
        )
        #expect(!readCalled)
        #expect(attemptedVias == ["ax-insert"])
        #expect(uncertainInsert?.structured?["via"] == "ax-insert")
        #expect(uncertainInsert?.structured?["effect"] == "unverifiable")

        // When ax-insert fails and reading is skipped, insert returns nil instead of overwriting AXValue with ""+text.
        var fallbackVias: [String] = []
        let noValueOverwrite = try await KeyboardInput.insert(
            "secret", ticket: ticket, secure: true,
            read: { readCalled = true; return "old" },
            write: { _, _, via in
                fallbackVias.append(via)
                return false
            }
        )
        #expect(!readCalled)
        #expect(fallbackVias == ["ax-insert"])
        #expect(noValueOverwrite == nil)

        // applySetValue skips readback when initial or post-write decision is uncertain/secure.
        for (initial, post): (KeyboardInput.ValueReadDecision, KeyboardInput.ValueReadDecision) in [
            (.skipUncertain, .allowed),
            (.skipSecure, .allowed),
            (.allowed, .skipUncertain),
            (.allowed, .skipSecure),
        ] {
            var setValueReadCalled = false
            let res = try KeyboardInput.applySetValue(
                initialDecision: initial,
                writeValue: { true },
                readbackDecision: { post },
                readValue: { setValueReadCalled = true; return "abc" },
                expected: "abc",
                background: true
            )
            #expect(!setValueReadCalled)
            #expect(!res.isError)
            #expect(res.structured?["effect"] == "unverifiable")
        }

        // applySetValue confirms when both decisions are allowed and readback matches.
        let confirmed = try KeyboardInput.applySetValue(
            initialDecision: .allowed,
            writeValue: { true },
            readbackDecision: { .allowed },
            readValue: { "abc" },
            expected: "abc",
            background: true
        )
        #expect(confirmed.structured?["effect"] == "confirmed")
    }

    // MARK: - R2 #2 Strict AX window matching for overlapping same-size windows

    @Test func overlappingSameSizeWindowsNeverResolveOwnershipAsOwned() {
        let sharedBounds = CGRect(x: 100, y: 100, width: 600, height: 400)
        let winA = WindowInfo(
            pid: 42, windowId: 100, appName: "Demo", title: "Doc A",
            bounds: sharedBounds, layer: 0, isOnScreen: true, zIndex: 2, alpha: 1
        )
        let winB = WindowInfo(
            pid: 42, windowId: 200, appName: "Demo", title: "Doc B",
            bounds: sharedBounds, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
        )
        let winAUntitled = WindowInfo(
            pid: 42, windowId: 100, appName: "Demo", title: "",
            bounds: sharedBounds, layer: 0, isOnScreen: true, zIndex: 2, alpha: 1
        )
        let winBUntitled = WindowInfo(
            pid: 42, windowId: 200, appName: "Demo", title: "",
            bounds: sharedBounds, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
        )

        // Core R2 #2 trigger: A and B overlap with identical size; AX only exposes A with windowID == 0.
        // Target is B (windowId 200), focused element's AXWindow is candidate 0 (A). Must be .unknown, NOT .owned!
        let ownershipOnB = InputTarget.evaluateOwnershipWithWindowMatching(
            targetPID: 42, targetWindowID: 200, nodePID: 42,
            windowNodeID: 0, windowNodeCandidateIndex: 0,
            selfWindowID: 0, selfCandidateIndex: nil,
            ancestorWindowIDs: [],
            cgWindows: [winAUntitled, winBUntitled],
            axWindowCandidates: [(id: 0, frame: sharedBounds, title: "")]
        )
        #expect(ownershipOnB == .unknown)

        // Even with distinct window titles where AX reports A's title, targeting B must still be .unknown.
        let ownershipOnBWithTitles = InputTarget.evaluateOwnershipWithWindowMatching(
            targetPID: 42, targetWindowID: 200, nodePID: 42,
            windowNodeID: 0, windowNodeCandidateIndex: 0,
            selfWindowID: 0, selfCandidateIndex: nil,
            ancestorWindowIDs: [(windowID: 0, candidateIndex: 0, isApplication: false)],
            cgWindows: [winA, winB],
            axWindowCandidates: [(id: 0, frame: sharedBounds, title: "Doc A")]
        )
        #expect(ownershipOnBWithTitles == .unknown)

        // Same-size untitled overlap with two unknown-ID AX candidates -> ambiguous for both A and B -> .unknown.
        for targetID: CGWindowID in [100, 200] {
            let ownership = InputTarget.evaluateOwnershipWithWindowMatching(
                targetPID: 42, targetWindowID: targetID, nodePID: 42,
                windowNodeID: 0, windowNodeCandidateIndex: 0,
                selfWindowID: 0, selfCandidateIndex: nil,
                ancestorWindowIDs: [],
                cgWindows: [winAUntitled, winBUntitled],
                axWindowCandidates: [
                    (id: 0, frame: sharedBounds, title: ""),
                    (id: 0, frame: sharedBounds, title: ""),
                ]
            )
            #expect(ownership == .unknown)
        }

        // Unique mapping succeeds: single CG window matching geometry + single unknown-ID AX window -> .owned.
        let otherBounds = CGRect(x: 800, y: 100, width: 500, height: 300)
        let winOther = WindowInfo(
            pid: 42, windowId: 300, appName: "Demo", title: "Other",
            bounds: otherBounds, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
        )
        let uniqueOwnership = InputTarget.evaluateOwnershipWithWindowMatching(
            targetPID: 42, targetWindowID: 200, nodePID: 42,
            windowNodeID: 0, windowNodeCandidateIndex: 0,
            selfWindowID: 0, selfCandidateIndex: nil,
            ancestorWindowIDs: [],
            cgWindows: [winBUntitled, winOther],
            axWindowCandidates: [(id: 0, frame: sharedBounds, title: "")]
        )
        #expect(uniqueOwnership == .owned)

        // Exact non-zero ID on A claims A, leaving B as the sole unmatched CG window matching unknown candidate 1 -> .owned.
        let afterExactClaim = InputTarget.evaluateOwnershipWithWindowMatching(
            targetPID: 42, targetWindowID: 200, nodePID: 42,
            windowNodeID: 0, windowNodeCandidateIndex: 1,
            selfWindowID: 0, selfCandidateIndex: nil,
            ancestorWindowIDs: [],
            cgWindows: [winA, winB],
            axWindowCandidates: [
                (id: 100, frame: sharedBounds, title: "Doc A"),
                (id: 0, frame: sharedBounds, title: ""),
            ]
        )
        #expect(afterExactClaim == .owned)
    }

    // MARK: - R2 #3 Background pixel click text-field classification & batch stop

    @Test func backgroundPixelTextHitClassificationAndBatchStop() async throws {
        let pixel = CGPoint(x: 50, y: 20)
        let hitRect = CGRect(x: 10, y: 10, width: 100, height: 30)
        let disjointRect = CGRect(x: 200, y: 200, width: 100, height: 30)

        // 1. Not a text control -> .notTextField (proceed normally).
        #expect(PointerInput.classifyBackgroundPixelTextHit(
            hasTextField: false, hitFrame: hitRect, fieldFrame: nil, pixel: pixel,
            hitOwnership: .owned, fieldOwnership: .owned, fieldEnabled: true
        ) == .notTextField)

        // 2. Hit text control belongs to another window of the same app -> .notTextField.
        #expect(PointerInput.classifyBackgroundPixelTextHit(
            hasTextField: true, hitFrame: hitRect, fieldFrame: hitRect, pixel: pixel,
            hitOwnership: .otherWindow, fieldOwnership: .otherWindow, fieldEnabled: false
        ) == .notTextField)

        // 3. Reported frames do not contain the clicked pixel -> .notTextField.
        #expect(PointerInput.classifyBackgroundPixelTextHit(
            hasTextField: true, hitFrame: disjointRect, fieldFrame: disjointRect, pixel: pixel,
            hitOwnership: .unknown, fieldOwnership: .unknown, fieldEnabled: false
        ) == .notTextField)

        // 4. Hit text control whose ownership cannot be confirmed -> .unconfirmedOwnership (background_unavailable).
        #expect(PointerInput.classifyBackgroundPixelTextHit(
            hasTextField: true, hitFrame: hitRect, fieldFrame: nil, pixel: pixel,
            hitOwnership: .unknown, fieldOwnership: .unknown, fieldEnabled: true
        ) == .unconfirmedOwnership)
        #expect(PointerInput.classifyBackgroundPixelTextHit(
            hasTextField: true, hitFrame: hitRect, fieldFrame: hitRect, pixel: pixel,
            hitOwnership: .owned, fieldOwnership: .unknown, fieldEnabled: true
        ) == .unconfirmedOwnership)

        // 5. Hit owned but disabled text control -> .disabled (element_disabled).
        #expect(PointerInput.classifyBackgroundPixelTextHit(
            hasTextField: true, hitFrame: hitRect, fieldFrame: nil, pixel: pixel,
            hitOwnership: .owned, fieldOwnership: .owned, fieldEnabled: false
        ) == .disabled)

        // 6. Hit owned enabled text control (even via child element whose ancestor covers pixel) -> .focusable.
        #expect(PointerInput.classifyBackgroundPixelTextHit(
            hasTextField: true, hitFrame: nil, fieldFrame: hitRect, pixel: pixel,
            hitOwnership: .owned, fieldOwnership: .owned, fieldEnabled: true
        ) == .focusable)

        // 7. In run_steps, both background_unavailable and element_disabled stop the batch before subsequent type_text.
        for (errorCode, fallback) in [("background_unavailable", false), ("element_disabled", true)] {
            var executed: [String] = []
            let batch = try await RunSteps.run(ToolArgs([
                "pid": 100, "window_id": 12,
                "foreground_fallback": .bool(fallback),
                "steps": [
                    ["click": ["x": 50, "y": 20]],
                    ["type_text": ["text": "must not type into previous field"]],
                ],
            ])) { name, _ in
                executed.append(name)
                return .error(errorCode, "refused", completion: 1)
            }
            #expect(executed == ["click"])
            #expect(batch.isError)
            #expect(batch.errorCode == errorCode)
            #expect(batch.completion == 1)
            #expect(batch.structured?["completed"] == 0)
            #expect(batch.structured?["failed_at"] == 0)
        }
    }

    // MARK: - R2 #13 Focus confirmation budget & post-query ticket/deadline enforcement

    @Test func focusTextFieldRejectsOverBudgetOrAbortedQueriesAndSkipsPostDeadlinePoll() async throws {
        // 1. Single AX query blocks past the 300ms deadline (e.g. 600ms) and then returns true:
        //    must reject with background_unavailable and attempt restore under canRestore.
        do {
            let guardInst = InputGuard(ensureTap: { true })
            let ticket = try guardInst.begin()
            var fakeNow: TimeInterval = 100.0
            var restored = false
            do {
                _ = try await PointerInput.focusTextFieldWithBudget(
                    alreadyFocused: { false },
                    setFocused: { true },
                    isFocusedNow: { remainingSec in
                        #expect(remainingSec <= 0.301)
                        fakeNow += 0.6 // simulate 600ms blocked AX IPC
                        return true
                    },
                    canRestore: { true },
                    restorePrevious: { restored = true; return true },
                    ticket: ticket,
                    timeoutMs: 300,
                    pollIntervalMs: 15,
                    now: { fakeNow },
                    pause: { ms in fakeNow += ms / 1000 }
                )
                Issue.record("Expected background_unavailable when AX query exceeded 300ms budget")
            } catch let error as ToolError {
                #expect(error.code == "background_unavailable")
                #expect(error.completion == 1)
                #expect(restored)
            }
        }

        // 2. Emergency stop (double-Esc) fires while isFocusedNow is blocked, then query returns true:
        //    must reject with user_aborted and restore previous focus when canRestore is true.
        do {
            let guardInst = InputGuard(ensureTap: { true })
            let ticket = try guardInst.begin()
            var fakeNow: TimeInterval = 200.0
            var restored = false
            do {
                _ = try await PointerInput.focusTextFieldWithBudget(
                    alreadyFocused: { false },
                    setFocused: { true },
                    isFocusedNow: { _ in
                        let t = ProcessInfo.processInfo.systemUptime
                        guardInst.recordKeyDown(Int64(kVK_Escape), at: t)
                        guardInst.recordKeyDown(Int64(kVK_Escape), at: t + 0.05)
                        fakeNow += 0.05
                        return true
                    },
                    canRestore: { true },
                    restorePrevious: { restored = true; return true },
                    ticket: ticket,
                    timeoutMs: 300,
                    pollIntervalMs: 15,
                    now: { fakeNow },
                    pause: { ms in fakeNow += ms / 1000 }
                )
                Issue.record("Expected user_aborted when emergency stop fired during focus query")
            } catch let error as ToolError {
                #expect(error.code == "user_aborted")
                #expect(restored)
            }
        }

        // 3. Emergency stop during query when user has already moved focus elsewhere (canRestore == false):
        //    must still throw user_aborted without calling restorePrevious.
        do {
            let guardInst = InputGuard(ensureTap: { true })
            let ticket = try guardInst.begin()
            var fakeNow: TimeInterval = 250.0
            var restoreCalls = 0
            do {
                _ = try await PointerInput.focusTextFieldWithBudget(
                    alreadyFocused: { false },
                    setFocused: { true },
                    isFocusedNow: { _ in
                        let t = ProcessInfo.processInfo.systemUptime
                        guardInst.recordKeyDown(Int64(kVK_Escape), at: t)
                        guardInst.recordKeyDown(Int64(kVK_Escape), at: t + 0.05)
                        return true
                    },
                    canRestore: { false },
                    restorePrevious: { restoreCalls += 1; return true },
                    ticket: ticket,
                    timeoutMs: 300,
                    pollIntervalMs: 15,
                    now: { fakeNow },
                    pause: { ms in fakeNow += ms / 1000 }
                )
                Issue.record("Expected user_aborted")
            } catch let error as ToolError {
                #expect(error.code == "user_aborted")
                #expect(restoreCalls == 0)
            }
        }

        // 4. Budget exhausted after final pause: MUST NOT execute an extra post-loop AX query.
        do {
            let guardInst = InputGuard(ensureTap: { true })
            let ticket = try guardInst.begin()
            var fakeNow: TimeInterval = 300.0
            var queryCount = 0
            var observedBudgets: [TimeInterval] = []
            do {
                _ = try await PointerInput.focusTextFieldWithBudget(
                    alreadyFocused: { false },
                    setFocused: { true },
                    isFocusedNow: { remaining in
                        queryCount += 1
                        observedBudgets.append(remaining)
                        // Would return true on a 5th (post-deadline) query if one were erroneously issued.
                        return queryCount >= 5
                    },
                    canRestore: { false },
                    restorePrevious: { false },
                    ticket: ticket,
                    timeoutMs: 60,
                    pollIntervalMs: 15,
                    now: { fakeNow },
                    pause: { ms in fakeNow += ms / 1000 }
                )
                Issue.record("Expected background_unavailable when budget exhausted")
            } catch let error as ToolError {
                #expect(error.code == "background_unavailable")
                #expect(queryCount == 4)
                #expect(observedBudgets.count == 4)
                #expect(observedBudgets.allSatisfy { $0 > 0 })
                #expect(observedBudgets[0] > observedBudgets[3])
            }
        }

        // 5. Confirmation within budget passes decreasing remaining budget and succeeds.
        do {
            let guardInst = InputGuard(ensureTap: { true })
            let ticket = try guardInst.begin()
            var fakeNow: TimeInterval = 400.0
            var polls = 0
            let handle = try await PointerInput.focusTextFieldWithBudget(
                alreadyFocused: { false },
                setFocused: { true },
                isFocusedNow: { _ in
                    polls += 1
                    fakeNow += 0.01
                    return polls == 2
                },
                canRestore: { true },
                restorePrevious: { true },
                ticket: ticket,
                timeoutMs: 300,
                pollIntervalMs: 15,
                now: { fakeNow },
                pause: { ms in fakeNow += ms / 1000 }
            )
            #expect(handle != nil)
            #expect(polls == 2)
        }
    }

    // MARK: - R2 #5 Emergency stop checks tightly bound to foreground activate/raise and launch_app

    @Test func foregroundActivateAndRaiseRespectEmergencyStopAndSideEffectCompletion() async throws {
        // 1. Emergency stop triggers while waiting to enter MainActor -> neither activate nor raise runs, completion=1.
        do {
            let guardInst = InputGuard(ensureTap: { true })
            let ticket = try guardInst.begin()
            var activated = false
            var marked = false
            var raised = false
            do {
                try await InputTarget.activateAndRaiseForForeground(
                    sameApp: false,
                    checkTicket: { after in
                        try ExecutionContext.checkWriteTicket(ticket, afterSideEffect: after)
                    },
                    runOnMain: { body in
                        // Abort fires during MainActor scheduling gap before the closure runs.
                        let t = ProcessInfo.processInfo.systemUptime
                        guardInst.recordKeyDown(Int64(kVK_Escape), at: t)
                        guardInst.recordKeyDown(Int64(kVK_Escape), at: t + 0.05)
                        try body()
                    },
                    activateApp: { activated = true },
                    raiseWindow: { raised = true },
                    markAppActivated: { marked = true },
                    isFrontAndRaised: { true },
                    pause: { _ in }
                )
                Issue.record("Expected user_aborted before activation")
            } catch let error as ToolError {
                #expect(error.code == "user_aborted")
                #expect(error.completion == 1)
                #expect(!activated)
                #expect(!marked)
                #expect(!raised)
            }
        }

        // 2. Emergency stop fires AFTER activateApp and BEFORE raiseWindow -> raiseWindow does NOT run, completion=2.
        do {
            let guardInst = InputGuard(ensureTap: { true })
            let ticket = try guardInst.begin()
            var activated = false
            var marked = false
            var raised = false
            var restored = false
            do {
                _ = try await InputTarget.deliverWithRestore(
                    activate: {
                        try await InputTarget.activateAndRaiseForForeground(
                            sameApp: false,
                            checkTicket: { after in
                                try ExecutionContext.checkWriteTicket(ticket, afterSideEffect: after)
                            },
                            runOnMain: { body in try body() },
                            activateApp: {
                                activated = true
                                let t = ProcessInfo.processInfo.systemUptime
                                guardInst.recordKeyDown(Int64(kVK_Escape), at: t)
                                guardInst.recordKeyDown(Int64(kVK_Escape), at: t + 0.05)
                            },
                            raiseWindow: { raised = true },
                            markAppActivated: { marked = true },
                            isFrontAndRaised: { true },
                            pause: { _ in }
                        )
                    },
                    action: { inputResult("hid-events") },
                    restore: { restored = true; return true }
                )
                Issue.record("Expected user_aborted between activate and raise")
            } catch let error as ToolError {
                #expect(error.code == "user_aborted")
                #expect(error.completion == 2)
                #expect(activated)
                #expect(marked)
                #expect(!raised)
                #expect(restored)
            }
        }

        // 3. Emergency stop fires during wait AND wait exceeds 800ms deadline -> returns user_aborted (completion=2), not timeout.
        do {
            let guardInst = InputGuard(ensureTap: { true })
            let ticket = try guardInst.begin()
            var fakeNow: TimeInterval = 500.0
            do {
                try await InputTarget.activateAndRaiseForForeground(
                    sameApp: true,
                    timeoutSec: 0.8,
                    pollIntervalMs: 15,
                    now: { fakeNow },
                    checkTicket: { after in
                        try ExecutionContext.checkWriteTicket(ticket, afterSideEffect: after)
                    },
                    runOnMain: { body in try body() },
                    activateApp: {},
                    raiseWindow: {},
                    markAppActivated: {},
                    isFrontAndRaised: {
                        // Simulate slow AX query exceeding 800ms during which double-Esc fires.
                        let t = ProcessInfo.processInfo.systemUptime
                        guardInst.recordKeyDown(Int64(kVK_Escape), at: t)
                        guardInst.recordKeyDown(Int64(kVK_Escape), at: t + 0.05)
                        fakeNow += 1.0
                        return false
                    },
                    pause: { _ in
                        try ticket.check()
                    }
                )
                Issue.record("Expected user_aborted instead of timeout")
            } catch let error as ToolError {
                #expect(error.code == "user_aborted")
                #expect(error.completion == 2)
            }
        }

        // 4. launch_app invokeOpenOnMain runs checkBeforeOpen and startOpen synchronously on MainActor;
        //    aborted ticket never invokes startOpen.
        var checkOnMain = false
        var startOnMain = false
        let launchedVal: Int = try await AppLauncherTool.invokeOpenOnMain(
            checkBeforeOpen: { checkOnMain = Thread.isMainThread },
            startOpen: { finish in
                startOnMain = Thread.isMainThread
                finish(.success(77))
            }
        )
        #expect(launchedVal == 77)
        #expect(checkOnMain)
        #expect(startOnMain)

        var abortedStartCalled = false
        do {
            let _: Int = try await AppLauncherTool.invokeOpenOnMain(
                checkBeforeOpen: { throw ToolError("user_aborted", "stopped", completion: 1) },
                startOpen: { finish in
                    abortedStartCalled = true
                    finish(.success(1))
                }
            )
            Issue.record("Expected user_aborted from invokeOpenOnMain")
        } catch let error as ToolError {
            #expect(error.code == "user_aborted")
            #expect(error.completion == 1)
            #expect(!abortedStartCalled)
        }
    }

    // MARK: - R2 #7 launch_app protected target checks before & after LaunchServices

    @Test func launchAppRejectsProtectedTargetsBeforeOpenAndReportsCompletion2AfterOpen() async throws {
        // 1. Pure pre-open guard: rejects protected bundle IDs, allows test fixture, rejects protected reused PID.
        for protectedBid in ["cn.nexorai.nexbot.mac", "CN.NEXORAI.NEXBOT", "cn.nexorai.nexbot.computer"] {
            do {
                try AppLauncherTool.assertLaunchTargetNotProtected(
                    requestedBundleId: nil,
                    resolvedBundleId: protectedBid,
                    existingInstance: nil,
                    willReuseExistingInstance: false
                )
                Issue.record("Expected \(protectedBid) to be rejected before open")
            } catch let error as ToolError {
                #expect(error.code == "self_target")
                #expect(error.completion == 1)
            }
        }

        // Test fixture must remain launchable.
        try AppLauncherTool.assertLaunchTargetNotProtected(
            requestedBundleId: Apps.fixtureBundleID,
            resolvedBundleId: Apps.fixtureBundleID,
            existingInstance: nil,
            willReuseExistingInstance: false
        )

        // Existing protected host PID (non-NexBot bundle, e.g. Terminal) blocked when reusing existing instance.
        let protectedHost = AppLauncherTool.LaunchedProcessInfo(
            pid: 9999, bundleId: "com.apple.Terminal", name: "Terminal", isTerminated: { false }
        )
        do {
            try AppLauncherTool.assertLaunchTargetNotProtected(
                requestedBundleId: "com.apple.Terminal",
                resolvedBundleId: "com.apple.Terminal",
                existingInstance: protectedHost,
                willReuseExistingInstance: true,
                isProtectedPID: { $0 == 9999 }
            )
            Issue.record("Expected protected reused PID to be rejected before open")
        } catch let error as ToolError {
            #expect(error.code == "self_target")
            #expect(error.completion == 1)
        }

        // 2. runLaunch with protected resolved bundle ID + createsNewInstance:true -> openApp NEVER called, completion=1.
        let nexbotMac = AppLauncherTool.ResolvedApp(
            url: URL(fileURLWithPath: "/Applications/NexBot.app"),
            bundleId: "cn.nexorai.nexbot.mac",
            name: "NexBot",
            explicitPath: false
        )
        var openCalled = false
        do {
            _ = try await AppLauncherTool.runLaunch(
                bundleId: "cn.nexorai.nexbot.mac", name: nil, path: nil, urls: nil, createsNewInstance: true,
                resolveApp: { _, _, _ in nexbotMac },
                findRunningApp: { _, _, _ in nil },
                hasOtherCopyRunning: { _, _ in false },
                currentFrontmostPid: { 10 },
                openApp: { _, _, _, _ in
                    openCalled = true
                    return AppLauncherTool.LaunchedProcessInfo(pid: 88, bundleId: "cn.nexorai.nexbot.mac", name: "NexBot", isTerminated: { false })
                },
                windowsForPid: { _ in [] },
                restorePriorFront: { _, _ in nil },
                checkTicket: { _, _, _ in }
            )
            Issue.record("Expected self_target for createsNewInstance:true")
        } catch let error as ToolError {
            #expect(error.code == "self_target")
            #expect(error.completion == 1)
            #expect(!openCalled)
        }

        // 3. runLaunch with protected resolved bundle ID + URLs -> openApp NEVER called, completion=1.
        do {
            _ = try await AppLauncherTool.runLaunch(
                bundleId: nil, name: "NexBot", path: nil, urls: ["https://example.com"], createsNewInstance: false,
                resolveApp: { _, _, _ in nexbotMac },
                findRunningApp: { _, _, _ in nil },
                hasOtherCopyRunning: { _, _ in false },
                currentFrontmostPid: { 10 },
                openApp: { _, _, _, _ in
                    openCalled = true
                    return AppLauncherTool.LaunchedProcessInfo(pid: 88, bundleId: "cn.nexorai.nexbot.mac", name: "NexBot", isTerminated: { false })
                },
                windowsForPid: { _ in [] },
                restorePriorFront: { _, _ in nil },
                checkTicket: { _, _, _ in }
            )
            Issue.record("Expected self_target for protected app with URLs")
        } catch let error as ToolError {
            #expect(error.code == "self_target")
            #expect(error.completion == 1)
            #expect(!openCalled)
        }

        // 4. runLaunch reusing an existing protected host PID to open URLs -> openApp NEVER called, completion=1.
        let hostApp = AppLauncherTool.ResolvedApp(
            url: URL(fileURLWithPath: "/System/Applications/Utilities/Terminal.app"),
            bundleId: "com.apple.Terminal",
            name: "Terminal",
            explicitPath: false
        )
        do {
            _ = try await AppLauncherTool.runLaunch(
                bundleId: "com.apple.Terminal", name: nil, path: nil, urls: ["https://example.com"], createsNewInstance: false,
                resolveApp: { _, _, _ in hostApp },
                findRunningApp: { _, _, _ in protectedHost },
                hasOtherCopyRunning: { _, _ in false },
                currentFrontmostPid: { 10 },
                openApp: { _, _, _, _ in
                    openCalled = true
                    return protectedHost
                },
                windowsForPid: { _ in [] },
                restorePriorFront: { _, _ in nil },
                checkTicket: { _, _, _ in },
                isProtectedPID: { $0 == 9999 }
            )
            Issue.record("Expected self_target before reusing protected PID for URL open")
        } catch let error as ToolError {
            #expect(error.code == "self_target")
            #expect(error.completion == 1)
            #expect(!openCalled)
        }

        // 5. Target whose protection is only discoverable AFTER openApp returns -> returns self_target with completion=2.
        let opaqueWrapper = AppLauncherTool.ResolvedApp(
            url: URL(fileURLWithPath: "/tmp/Wrapper.app"),
            bundleId: nil,
            name: "Wrapper",
            explicitPath: true
        )
        var restoredPriorFront = false
        do {
            _ = try await AppLauncherTool.runLaunch(
                bundleId: nil, name: nil, path: "/tmp/Wrapper.app", urls: nil, createsNewInstance: false,
                resolveApp: { _, _, _ in opaqueWrapper },
                findRunningApp: { _, _, _ in nil },
                hasOtherCopyRunning: { _, _ in false },
                currentFrontmostPid: { 10 },
                openApp: { _, _, _, _ in
                    openCalled = true
                    return AppLauncherTool.LaunchedProcessInfo(pid: 7777, bundleId: "cn.nexorai.nexbot.mac", name: "NexBot", isTerminated: { false })
                },
                windowsForPid: { _ in [] },
                restorePriorFront: { prior, launched in
                    #expect(prior == 10)
                    #expect(launched == 7777)
                    restoredPriorFront = true
                    return true
                },
                checkTicket: { _, _, _ in },
                isProtectedPID: { $0 == 7777 }
            )
            Issue.record("Expected post-launch self_target with completion=2")
        } catch let error as ToolError {
            #expect(openCalled)
            #expect(restoredPriorFront)
            #expect(error.code == "self_target")
            #expect(error.completion == 2)
            #expect(error.structured?["pid"] == 7777)
            #expect(error.structured?["self_activation_suppressed"] == true)
        }
    }

    // MARK: - R2 #8 RunSteps omits `observed` when final observation has no usable tree or screenshot

    @Test func runStepsDoesNotSetObservedForDegradedEmptyObservation() async throws {
        let store = SnapshotStore()
        let bounds = CGRect(x: 0, y: 0, width: 640, height: 480)
        let winInfo = WindowInfo(
            pid: 100, windowId: 12, appName: "Demo", title: "Main",
            bounds: bounds, layer: 0, isOnScreen: true, zIndex: 1, alpha: 1
        )
        let params = SnapshotParams(query: nil, maxElements: 250, maxDepth: 25)
        let origEl = ElementRef(
            index: 0, element: AXUIElementCreateSystemWide(), role: "AXWindow", subrole: "",
            label: "Main", identifier: "", value: nil, frame: bounds, enabled: true,
            focused: false, selected: false, actions: [], depth: 0, parentIndex: nil,
            signature: "AXWindow|Main|#0"
        )
        store.register(WindowSnapshot(
            id: "s00000010", pid: 100, windowId: 12, params: params,
            elements: [origEl], appName: "Demo", windowTitle: "Main", windowFrame: bounds
        ))

        // 1. ax_window_unresolved without screenshot -> preserves diagnostics, MUST NOT set `observed`.
        let degradedTreeObs = try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "Main",
            includeTree: true,
            axWindowResolved: false,
            params: params,
            since: "latest",
            query: nil,
            treeFormat: "markdown",
            captured: nil,
            walk: nil,
            initialDegradedReasons: ["ax_window_unresolved"],
            store: store
        )
        let batchAXUnresolved = try await RunSteps.run(ToolArgs([
            "pid": 100, "window_id": 12,
            "steps": [["click": ["x": 10, "y": 20]]],
            "observe": [:],
        ])) { name, _ in
            if name == "get_window_state" { return degradedTreeObs }
            return inputResult("pid-events")
        }
        #expect(!batchAXUnresolved.isError)
        #expect(batchAXUnresolved.structured?["observed"] == nil)
        #expect(batchAXUnresolved.structured?["observation_error"] == "ax_window_unresolved")
        #expect(batchAXUnresolved.structured?["observation"]?["degraded_reason"] == "ax_window_unresolved")
        #expect(batchAXUnresolved.structured?["observation"]?["snapshot_id"]?.isNull == true)
        #expect(batchAXUnresolved.structured?["observation"]?["snapshot_preserved"] == true)
        #expect(batchAXUnresolved.structured?["observation"]?["observation_valid"] == false)

        // 2. Screenshot-only observation where capture failed (px_capture_unavailable) -> MUST NOT set `observed`.
        let degradedShotObs = try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "Main",
            includeTree: false,
            axWindowResolved: false,
            params: params,
            since: nil,
            query: nil,
            treeFormat: "markdown",
            captured: nil,
            walk: nil,
            initialDegradedReasons: ["px_capture_unavailable"],
            store: store
        )
        let batchShotUnavailable = try await RunSteps.run(ToolArgs([
            "pid": 100, "window_id": 12,
            "steps": [["click": ["x": 10, "y": 20]]],
            "observe": ["include_accessibility_tree": false, "include_screenshot": true],
        ])) { name, _ in
            if name == "get_window_state" { return degradedShotObs }
            return inputResult("pid-events")
        }
        #expect(!batchShotUnavailable.isError)
        #expect(batchShotUnavailable.structured?["observed"] == nil)
        #expect(batchShotUnavailable.structured?["observation_error"] == "px_capture_unavailable")
        #expect(batchShotUnavailable.structured?["observation"]?["screenshot"]?.isNull == true)
        #expect(batchShotUnavailable.structured?["observation"]?["observation_valid"] == false)

        // 3. Screenshot-only observation that actually captured a screenshot -> DOES set `observed`.
        let validShot = CapturedImage(
            jpeg: Data([0xFF, 0xD8, 0xFF, 0xD9]),
            width: 320, height: 240, nativeWidth: 640, nativeHeight: 480, scaleFactor: 2.0,
            geometry: PixelGeometry(frame: bounds, imageSize: CGSize(width: 320, height: 240))
        )
        let validShotObs = try ObserveTools.finalizeWindowObservation(
            windowInfo: winInfo,
            resolvedTitle: "Main",
            includeTree: false,
            axWindowResolved: false,
            params: params,
            since: nil,
            query: nil,
            treeFormat: "markdown",
            captured: validShot,
            walk: nil,
            initialDegradedReasons: [],
            store: store
        )
        let batchValidShot = try await RunSteps.run(ToolArgs([
            "pid": 100, "window_id": 12,
            "steps": [["click": ["x": 10, "y": 20]]],
            "observe": ["include_accessibility_tree": false, "include_screenshot": true],
        ])) { name, _ in
            if name == "get_window_state" { return validShotObs }
            return inputResult("pid-events")
        }
        #expect(!batchValidShot.isError)
        #expect(batchValidShot.structured?["observed"] == ["pid": 100, "window_id": 12])
        #expect(batchValidShot.structured?["observation_error"] == nil)
        #expect(batchValidShot.structured?["observation"]?["observation_valid"] == true)
        #expect(batchValidShot.images.count == 1)
    }
}
