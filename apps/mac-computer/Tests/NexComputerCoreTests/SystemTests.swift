import AppKit
import XCTest
@testable import NexComputerCore

private final class MockPasteboardClient: PasteboardClient {
    var clearCount = 0
    var currentChangeCount = 10
    var nextSetStringResult = true
    var nextWriteImageResult = true
    var nextWriteFileResult = true
    var storedString: String?
    var storedTypes: [String] = []
    var readableImage = false
    var storedFileURLs: [URL] = []
    var bumpChangeCountAfterWrite = false

    func clearContents() -> Int {
        clearCount += 1
        currentChangeCount += 1
        storedString = nil
        storedTypes = []
        readableImage = false
        storedFileURLs = []
        return currentChangeCount
    }

    var changeCount: Int { currentChangeCount }
    var typeNames: [String] { storedTypes }

    func setString(_ string: String) -> Bool {
        if nextSetStringResult {
            storedString = string
            storedTypes = [NSPasteboard.PasteboardType.string.rawValue]
        }
        if bumpChangeCountAfterWrite {
            currentChangeCount += 1
        }
        return nextSetStringResult
    }

    func readString() -> String? { storedString }

    func writeImage(_ image: NSImage) -> Bool {
        if nextWriteImageResult {
            readableImage = true
            storedTypes = [NSPasteboard.PasteboardType.tiff.rawValue]
        }
        if bumpChangeCountAfterWrite {
            currentChangeCount += 1
        }
        return nextWriteImageResult
    }

    func canReadImage() -> Bool { readableImage }

    func writeFileURL(_ url: URL) -> Bool {
        if nextWriteFileResult {
            storedFileURLs = [url]
            storedTypes = [NSPasteboard.PasteboardType.fileURL.rawValue]
        }
        if bumpChangeCountAfterWrite {
            currentChangeCount += 1
        }
        return nextWriteFileResult
    }

    func readFileURLs() -> [URL] { storedFileURLs }
}

final class SystemTests: XCTestCase {
    func testAllSystemToolsRegistered() {
        let names = Set(SystemTools.all.map(\.name))
        let expected: Set<String> = [
            "check_permissions",
            "get_screen_size",
            "get_cursor_position",
            "list_apps",
            "launch_app",
            "bring_to_front",
            "set_window_frame",
            "clipboard_read",
            "clipboard_write",
        ]
        XCTAssertEqual(names, expected)
        for name in expected {
            XCTAssertNotNil(ToolRegistry.spec(name), "missing \(name) in ToolRegistry")
        }
    }

    func testListAppsMergeAndDeduplication() {
        let running: [RunningAppRecord] = [
            // Regular running apps (one active, one missing launchPath, one multi-instance)
            RunningAppRecord(name: "Safari", bundleId: "com.apple.Safari", pid: 200, active: false, launchPath: nil, isRegular: true),
            RunningAppRecord(name: "Calculator", bundleId: "com.apple.calculator", pid: 300, active: true, launchPath: "/System/Applications/Calculator.app", isRegular: true),
            RunningAppRecord(name: "Calculator", bundleId: "com.apple.calculator", pid: 301, active: false, launchPath: "/System/Applications/Calculator.app", isRegular: true),
            // Non-regular accessory apps: one installed (should surface via installed), one uninstalled helper (should be filtered out)
            RunningAppRecord(name: "NexComputer", bundleId: "cn.nexorai.nexbot.computer", pid: 400, active: false, launchPath: "/Users/me/Applications/NexComputer.app", isRegular: false),
            RunningAppRecord(name: "SomeAgentHelper", bundleId: "com.example.hiddenhelper", pid: 500, active: false, launchPath: "/System/Library/CoreServices/Hidden.app", isRegular: false),
            // Placeholder process with pid -1 should be ignored
            RunningAppRecord(name: "Device Hub", bundleId: "com.apple.dt.Devices", pid: -1, active: false, launchPath: "/Applications/Xcode.app/Contents/Applications/DeviceHub.app", isRegular: true),
        ]

        let installed: [InstalledAppRecord] = [
            // Already covered by regular running Safari -> deduped, also fills launchPath
            InstalledAppRecord(name: "Safari", bundleId: "com.apple.Safari", launchPath: "/Applications/Safari.app"),
            // Duplicate bundle_id in another directory -> deduped
            InstalledAppRecord(name: "Safari Copy", bundleId: "com.apple.safari", launchPath: "/System/Applications/Safari.app"),
            // Already covered by Calculator
            InstalledAppRecord(name: "Calculator", bundleId: "com.apple.calculator", launchPath: "/System/Applications/Calculator.app"),
            // Installed accessory app running with pid 400
            InstalledAppRecord(name: "NexComputer", bundleId: "cn.nexorai.nexbot.computer", launchPath: "/Users/me/Applications/NexComputer.app"),
            // Installed not running
            InstalledAppRecord(name: "TextEdit", bundleId: "com.apple.TextEdit", launchPath: "/System/Applications/TextEdit.app"),
            // Duplicate path for not-running app
            InstalledAppRecord(name: "TextEdit Dup", bundleId: nil, launchPath: "/System/Applications/TextEdit.app"),
            InstalledAppRecord(name: "Archive Utility", bundleId: "com.apple.archiveutility", launchPath: "/System/Applications/Utilities/Archive Utility.app"),
        ]

        let merged = AppCatalog.merge(running: running, installed: installed)

        // Hidden non-regular helper must not appear
        XCTAssertFalse(merged.contains(where: { $0.bundleId == "com.example.hiddenhelper" }))

        // Expected order:
        // 1. active running: Calculator (pid 300)
        // 2. other running alphabetically: Calculator (pid 301), NexComputer (pid 400), Safari (pid 200)
        // 3. stopped alphabetically: Archive Utility (pid 0), TextEdit (pid 0)
        XCTAssertEqual(merged.count, 6)
        XCTAssertEqual(merged[0].name, "Calculator")
        XCTAssertEqual(merged[0].pid, 300)
        XCTAssertTrue(merged[0].active)
        XCTAssertTrue(merged[0].running)

        XCTAssertEqual(merged[1].name, "Calculator")
        XCTAssertEqual(merged[1].pid, 301)
        XCTAssertFalse(merged[1].active)
        XCTAssertTrue(merged[1].running)

        XCTAssertEqual(merged[2].name, "NexComputer")
        XCTAssertEqual(merged[2].pid, 400)
        XCTAssertTrue(merged[2].running)

        XCTAssertEqual(merged[3].name, "Safari")
        XCTAssertEqual(merged[3].pid, 200)
        XCTAssertEqual(merged[3].launchPath, "/Applications/Safari.app")
        XCTAssertTrue(merged[3].running)

        XCTAssertEqual(merged[4].name, "Archive Utility")
        XCTAssertEqual(merged[4].pid, 0)
        XCTAssertFalse(merged[4].running)
        XCTAssertEqual(merged[4].kind, "desktop")

        XCTAssertEqual(merged[5].name, "TextEdit")
        XCTAssertEqual(merged[5].pid, 0)
        XCTAssertFalse(merged[5].running)
    }

    func testValidateLaunchURLs() throws {
        let existing: Set<String> = ["/tmp/doc.txt", "/Users/test/folder"]
        let urls = try AppCatalog.validateLaunchURLs(
            ["https://example.com/a", "http://localhost:8080", "/tmp/doc.txt", "file:///Users/test/folder"],
            fileExists: { existing.contains($0) }
        )
        XCTAssertEqual(urls.count, 4)
        XCTAssertEqual(urls[0].absoluteString, "https://example.com/a")
        XCTAssertEqual(urls[2].path, "/tmp/doc.txt")
        XCTAssertEqual(urls[3].path, "/Users/test/folder")

        XCTAssertThrowsError(try AppCatalog.validateLaunchURLs(["javascript:alert(1)"], fileExists: { _ in true }))
        XCTAssertThrowsError(try AppCatalog.validateLaunchURLs(["ssh://host"], fileExists: { _ in true }))
        XCTAssertThrowsError(try AppCatalog.validateLaunchURLs(["/nonexistent/file.txt"], fileExists: { _ in false }))
        XCTAssertThrowsError(try AppCatalog.validateLaunchURLs([""], fileExists: { _ in true }))
        XCTAssertThrowsError(try AppCatalog.validateLaunchURLs(["https://"], fileExists: { _ in true }))
    }

    func testClipboardTruncateText() {
        let short = Clipboard.truncateText("hello", limit: 10)
        XCTAssertEqual(short.text, "hello")
        XCTAssertFalse(short.truncated)
        XCTAssertEqual(short.originalLength, 5)

        let longStr = String(repeating: "a", count: 20_050)
        let trunc = Clipboard.truncateText(longStr)
        XCTAssertEqual(trunc.text.count, 20_000)
        XCTAssertTrue(trunc.truncated)
        XCTAssertEqual(trunc.originalLength, 20_050)
    }

    func testClipboardWriteArgumentValidation() async {
        // 0 args -> invalid_arguments
        let r0 = await ToolRegistry.invoke("clipboard_write", ToolArgs([:]))
        XCTAssertTrue(r0.isError)
        XCTAssertEqual(r0.errorCode, "invalid_arguments")

        // 2 args -> invalid_arguments
        let r2 = await ToolRegistry.invoke("clipboard_write", ToolArgs(["text": "a", "file_path": "/tmp"]))
        XCTAssertTrue(r2.isError)
        XCTAssertEqual(r2.errorCode, "invalid_arguments")

        // Relative file_path -> invalid_arguments
        let rRel = await ToolRegistry.invoke("clipboard_write", ToolArgs(["file_path": "relative/path.txt"]))
        XCTAssertTrue(rRel.isError)
        XCTAssertEqual(rRel.errorCode, "invalid_arguments")

        // Missing image_path -> invalid_arguments
        let rMissing = await ToolRegistry.invoke("clipboard_write", ToolArgs(["image_path": "/definitely/does/not/exist.png"]))
        XCTAssertTrue(rMissing.isError)
        XCTAssertEqual(rMissing.errorCode, "invalid_arguments")
    }

    func testWindowFrameTolerance() {
        let target = CGRect(x: 100, y: 120, width: 500, height: 400)
        XCTAssertTrue(WindowControl.frameMatches(CGRect(x: 101.5, y: 118.5, width: 502, height: 398), target, tolerance: 2.0))
        XCTAssertFalse(WindowControl.frameMatches(CGRect(x: 103, y: 120, width: 500, height: 400), target, tolerance: 2.0))
    }

    // MARK: #3 Strict AX window matching in WindowControl

    func testResolveWindowCandidateRejectsKnownMismatchedID() {
        let frame = CGRect(x: 100, y: 100, width: 600, height: 400)
        let target = WindowControl.WindowTargetDescriptor(windowId: 101, bounds: frame, title: "Doc A", layer: 0)
        // Window A (101) is missing from AX; Window B has the exact same frame & title but known different ID 202.
        let candidates = [
            WindowControl.AXWindowCandidate(index: 0, windowId: 202, frame: frame, title: "Doc A"),
        ]
        XCTAssertNil(WindowControl.resolveWindowCandidateIndex(target: target, candidates: candidates, siblingWindows: []))
    }

    func testResolveWindowCandidateExactMatchAndStrictFallback() {
        let frame = CGRect(x: 100, y: 100, width: 600, height: 400)
        let otherFrame = CGRect(x: 800, y: 100, width: 500, height: 300)
        let target = WindowControl.WindowTargetDescriptor(windowId: 101, bounds: frame, title: "Target", layer: 0)

        // 1. Exact ID match wins even when another candidate has the same frame.
        let exact = WindowControl.resolveWindowCandidateIndex(
            target: target,
            candidates: [
                WindowControl.AXWindowCandidate(index: 0, windowId: 202, frame: frame, title: "Target"),
                WindowControl.AXWindowCandidate(index: 1, windowId: 101, frame: otherFrame, title: "Old"),
            ],
            siblingWindows: []
        )
        XCTAssertEqual(exact, 1)

        // 2. Unknown ID (0) with matching frame + unique title match succeeds when no sibling shares frame or title.
        let siblingOther = WindowControl.WindowTargetDescriptor(windowId: 202, bounds: otherFrame, title: "Other", layer: 0)
        let byTitle = WindowControl.resolveWindowCandidateIndex(
            target: target,
            candidates: [
                WindowControl.AXWindowCandidate(index: 0, windowId: 202, frame: otherFrame, title: "Other"),
                WindowControl.AXWindowCandidate(index: 1, windowId: 0, frame: frame, title: "Target"),
            ],
            siblingWindows: [siblingOther]
        )
        XCTAssertEqual(byTitle, 1)

        // 3. Unknown ID (0) with matching frame is rejected when a sibling CG window has the same frame.
        let overlappingSibling = WindowControl.WindowTargetDescriptor(windowId: 202, bounds: frame, title: "Other", layer: 0)
        XCTAssertNil(WindowControl.resolveWindowCandidateIndex(
            target: target,
            candidates: [WindowControl.AXWindowCandidate(index: 0, windowId: 0, frame: frame, title: "Target")],
            siblingWindows: [overlappingSibling]
        ))

        // 4. Unknown ID (0) in multi-window app without title evidence is rejected.
        let untitledTarget = WindowControl.WindowTargetDescriptor(windowId: 101, bounds: frame, title: "", layer: 0)
        XCTAssertNil(WindowControl.resolveWindowCandidateIndex(
            target: untitledTarget,
            candidates: [
                WindowControl.AXWindowCandidate(index: 0, windowId: 0, frame: frame, title: ""),
                WindowControl.AXWindowCandidate(index: 1, windowId: 202, frame: otherFrame, title: "Other"),
            ],
            siblingWindows: [siblingOther]
        ))

        // 5. Unknown ID (0) in sole-window app with matching frame succeeds.
        let sole = WindowControl.resolveWindowCandidateIndex(
            target: untitledTarget,
            candidates: [WindowControl.AXWindowCandidate(index: 0, windowId: 0, frame: frame, title: "")],
            siblingWindows: []
        )
        XCTAssertEqual(sole, 0)
    }

    // MARK: #17 Bounded PermissionsProbe timeout

    func testPermissionsAwaitBoundedTimeoutAndCancellation() async {
        // 1. Fast completion returns immediately without waiting for timeout.
        let fastStart = Date()
        let fast = await PermissionsProbe.awaitBounded(
            seconds: 2.0,
            timeoutResult: "timeout",
            cancelledResult: "cancelled"
        ) { complete in
            complete("ok")
        }
        XCTAssertEqual(fast, "ok")
        XCTAssertLessThan(Date().timeIntervalSince(fastStart), 0.5)

        // 2. Hung callback (never completes) returns timeoutResult promptly instead of waiting indefinitely.
        final class LateBox: @unchecked Sendable {
            var complete: (@Sendable (String) -> Void)?
        }
        let lateBox = LateBox()
        let hungStart = Date()
        let hung = await PermissionsProbe.awaitBounded(
            seconds: 0.12,
            timeoutResult: "timeout",
            cancelledResult: "cancelled"
        ) { complete in
            lateBox.complete = complete
        }
        let hungElapsed = Date().timeIntervalSince(hungStart)
        XCTAssertEqual(hung, "timeout")
        XCTAssertLessThan(hungElapsed, 0.8)
        // Late callback after timeout must be a safe no-op (no double-resume crash).
        lateBox.complete?("too_late")

        // 3. Parent task cancellation returns cancelledResult immediately.
        let cancelStart = Date()
        let task = Task<String, Never> {
            await PermissionsProbe.awaitBounded(
                seconds: 5.0,
                timeoutResult: "timeout",
                cancelledResult: "cancelled"
            ) { _ in }
        }
        try? await Task.sleep(nanoseconds: 30_000_000)
        task.cancel()
        let cancelled = await task.value
        XCTAssertEqual(cancelled, "cancelled")
        XCTAssertLessThan(Date().timeIntervalSince(cancelStart), 0.8)
    }

    // MARK: #20 set_window_frame readback verification & error codes

    func testSetWindowFrameReadbackVerificationOutcomes() async throws {
        let target = CGRect(x: 100, y: 120, width: 500, height: 400)

        // 1. Both position and size rejected before any effect -> internal_error, completion=1.
        do {
            _ = try await WindowControl.applyAndVerifyWindowFrame(
                pid: 999,
                windowId: 42,
                targetFrame: target,
                retryDelayNs: 0,
                pollTimeout: 0,
                pollIntervalNs: 0,
                setPosition: { _ in false },
                setSize: { _ in false },
                readFrame: { target }
            )
            XCTFail("expected ToolError when AX rejects both position and size")
        } catch let err as ToolError {
            XCTAssertEqual(err.code, "internal_error")
            XCTAssertEqual(err.completion, 1)
        }

        // 2. Write accepted, readback always nil -> NEVER confirmed; returns unverifiable with completion=2.
        let unreadable = try await WindowControl.applyAndVerifyWindowFrame(
            pid: 999,
            windowId: 42,
            targetFrame: target,
            retryDelayNs: 1_000_000,
            pollTimeout: 0.02,
            pollIntervalNs: 5_000_000,
            setPosition: { _ in true },
            setSize: { _ in true },
            readFrame: { nil }
        )
        XCTAssertTrue(unreadable.isError)
        XCTAssertEqual(unreadable.errorCode, "unverifiable")
        XCTAssertEqual(unreadable.completion, 2)
        XCTAssertEqual(unreadable.structured?["effect"]?.stringValue, "unverifiable")
        XCTAssertEqual(unreadable.structured?["via"]?.stringValue, "ax-value")

        // 3. Write accepted, readback settles at clamped/different frame -> internal_error + reason=frame_mismatch, completion=2.
        let clamped = CGRect(x: 100, y: 120, width: 640, height: 400)
        let mismatch = try await WindowControl.applyAndVerifyWindowFrame(
            pid: 999,
            windowId: 42,
            targetFrame: target,
            retryDelayNs: 1_000_000,
            pollTimeout: 0.02,
            pollIntervalNs: 5_000_000,
            setPosition: { _ in true },
            setSize: { _ in true },
            readFrame: { clamped }
        )
        XCTAssertTrue(mismatch.isError)
        XCTAssertEqual(mismatch.errorCode, "internal_error")
        XCTAssertEqual(mismatch.completion, 2)
        XCTAssertEqual(mismatch.structured?["reason"]?.stringValue, "frame_mismatch")
        XCTAssertEqual(mismatch.structured?["actual"]?["width"]?.doubleValue, 640)
        XCTAssertNotEqual(mismatch.structured?["effect"]?.stringValue, "confirmed")

        // 4. First readback nil, retry readback matches within 2pt -> ok + confirmed + completion=1.
        var reads = 0
        let confirmed = try await WindowControl.applyAndVerifyWindowFrame(
            pid: 999,
            windowId: 42,
            targetFrame: target,
            retryDelayNs: 1_000_000,
            pollTimeout: 0.05,
            pollIntervalNs: 5_000_000,
            setPosition: { _ in true },
            setSize: { _ in true },
            readFrame: {
                reads += 1
                return reads >= 2 ? CGRect(x: 101, y: 120, width: 500, height: 399) : nil
            }
        )
        XCTAssertFalse(confirmed.isError)
        XCTAssertEqual(confirmed.completion, 1)
        XCTAssertEqual(confirmed.structured?["effect"]?.stringValue, "confirmed")
        XCTAssertEqual(confirmed.structured?["via"]?.stringValue, "ax-value")
    }

    // MARK: #21 Clipboard write verification and completion semantics

    func testClipboardWriteChecksReturnValueReadbackAndChangeCount() throws {
        // 1. Pre-clear rejection does NOT clear clipboard and throws completion=1.
        let pb0 = MockPasteboardClient()
        XCTAssertThrowsError(try Clipboard.writeForTesting(text: nil, imagePath: "/no/such/img.png", filePath: nil, pasteboard: pb0)) { error in
            let te = error as? ToolError
            XCTAssertEqual(te?.code, "invalid_arguments")
            XCTAssertEqual(te?.completion, 1)
        }
        XCTAssertEqual(pb0.clearCount, 0)

        // 2. Text setString returns false -> internal_error + completion=2 (clipboard was already cleared).
        let pbTextFail = MockPasteboardClient()
        pbTextFail.nextSetStringResult = false
        let rTextFail = try Clipboard.writeForTesting(text: "hello", imagePath: nil, filePath: nil, pasteboard: pbTextFail)
        XCTAssertTrue(rTextFail.isError)
        XCTAssertEqual(rTextFail.errorCode, "internal_error")
        XCTAssertEqual(rTextFail.completion, 2)
        XCTAssertEqual(rTextFail.structured?["effect"]?.stringValue, "unverifiable")
        XCTAssertEqual(pbTextFail.clearCount, 1)

        // 3. Text setString returns true, but another process bumps changeCount -> unverifiable + completion=2.
        let pbTextRace = MockPasteboardClient()
        pbTextRace.bumpChangeCountAfterWrite = true
        let rTextRace = try Clipboard.writeForTesting(text: "hello", imagePath: nil, filePath: nil, pasteboard: pbTextRace)
        XCTAssertTrue(rTextRace.isError)
        XCTAssertEqual(rTextRace.errorCode, "unverifiable")
        XCTAssertEqual(rTextRace.completion, 2)
        XCTAssertEqual(rTextRace.structured?["effect"]?.stringValue, "unverifiable")

        // 4. Text setString returns true + readback matches + changeCount unchanged -> ok + confirmed.
        let pbTextOk = MockPasteboardClient()
        let rTextOk = try Clipboard.writeForTesting(text: "hello", imagePath: nil, filePath: nil, pasteboard: pbTextOk)
        XCTAssertFalse(rTextOk.isError)
        XCTAssertEqual(rTextOk.completion, 1)
        XCTAssertEqual(rTextOk.structured?["effect"]?.stringValue, "confirmed")
        XCTAssertEqual(rTextOk.structured?["via"]?.stringValue, "pasteboard")

        // 5. Image write failure after clear -> internal_error + completion=2; readback race -> unverifiable + completion=2; ok -> confirmed.
        let tmpDir = FileManager.default.temporaryDirectory.appendingPathComponent("nc-clip-\(UUID().uuidString.prefix(8))")
        try FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tmpDir) }

        let imgURL = tmpDir.appendingPathComponent("dot.png")
        let bmp = NSBitmapImageRep(
            bitmapDataPlanes: nil,
            pixelsWide: 2,
            pixelsHigh: 2,
            bitsPerSample: 8,
            samplesPerPixel: 4,
            hasAlpha: true,
            isPlanar: false,
            colorSpaceName: .deviceRGB,
            bytesPerRow: 0,
            bitsPerPixel: 0
        )!
        let pngData = try XCTUnwrap(bmp.representation(using: .png, properties: [:]))
        try pngData.write(to: imgURL)

        let pbImgFail = MockPasteboardClient()
        pbImgFail.nextWriteImageResult = false
        let rImgFail = try Clipboard.writeForTesting(text: nil, imagePath: imgURL.path, filePath: nil, pasteboard: pbImgFail)
        XCTAssertTrue(rImgFail.isError)
        XCTAssertEqual(rImgFail.errorCode, "internal_error")
        XCTAssertEqual(rImgFail.completion, 2)

        let pbImgRace = MockPasteboardClient()
        pbImgRace.bumpChangeCountAfterWrite = true
        let rImgRace = try Clipboard.writeForTesting(text: nil, imagePath: imgURL.path, filePath: nil, pasteboard: pbImgRace)
        XCTAssertTrue(rImgRace.isError)
        XCTAssertEqual(rImgRace.errorCode, "unverifiable")
        XCTAssertEqual(rImgRace.completion, 2)

        let pbImgOk = MockPasteboardClient()
        let rImgOk = try Clipboard.writeForTesting(text: nil, imagePath: imgURL.path, filePath: nil, pasteboard: pbImgOk)
        XCTAssertFalse(rImgOk.isError)
        XCTAssertEqual(rImgOk.structured?["effect"]?.stringValue, "confirmed")

        // 6. File write failure -> completion=2; race -> unverifiable; ok -> confirmed.
        let pbFileFail = MockPasteboardClient()
        pbFileFail.nextWriteFileResult = false
        let rFileFail = try Clipboard.writeForTesting(text: nil, imagePath: nil, filePath: imgURL.path, pasteboard: pbFileFail)
        XCTAssertTrue(rFileFail.isError)
        XCTAssertEqual(rFileFail.errorCode, "internal_error")
        XCTAssertEqual(rFileFail.completion, 2)

        let pbFileOk = MockPasteboardClient()
        let rFileOk = try Clipboard.writeForTesting(text: nil, imagePath: nil, filePath: imgURL.path, pasteboard: pbFileOk)
        XCTAssertFalse(rFileOk.isError)
        XCTAssertEqual(rFileOk.structured?["effect"]?.stringValue, "confirmed")
    }

    // MARK: #22 launch_app file URL host validation & explicit bundle path matching

    func testValidateLaunchURLsRejectsRemoteFileURLHost() throws {
        let existing: Set<String> = ["/tmp/doc.txt", "/Users/test/my doc.txt"]
        let ok = try AppCatalog.validateLaunchURLs(
            ["file:///tmp/doc.txt", "file://localhost/tmp/doc.txt", "file://LOCALHOST/Users/test/my%20doc.txt"],
            fileExists: { existing.contains($0) }
        )
        XCTAssertEqual(ok.map(\.path), ["/tmp/doc.txt", "/tmp/doc.txt", "/Users/test/my doc.txt"])

        // Remote host in file:// URL must be rejected even if the path exists locally.
        XCTAssertThrowsError(try AppCatalog.validateLaunchURLs(["file://evil.example.com/tmp/doc.txt"], fileExists: { existing.contains($0) }))
        XCTAssertThrowsError(try AppCatalog.validateLaunchURLs(["file://127.0.0.1/tmp/doc.txt"], fileExists: { existing.contains($0) }))
        XCTAssertThrowsError(try AppCatalog.validateLaunchURLs(["file://user@localhost/tmp/doc.txt"], fileExists: { existing.contains($0) }))
        XCTAssertThrowsError(try AppCatalog.validateLaunchURLs(["file://localhost:8080/tmp/doc.txt"], fileExists: { existing.contains($0) }))
        XCTAssertThrowsError(try AppCatalog.validateLaunchURLs(["file:///tmp/doc.txt?q=1"], fileExists: { existing.contains($0) }))
        XCTAssertThrowsError(try AppCatalog.validateLaunchURLs(["file:///tmp/doc.txt#frag"], fileExists: { existing.contains($0) }))
    }

    func testSelectRunningAppRespectsExplicitPathOverBundleID() {
        let copyA = AppLauncherTool.RunningAppMatchCandidate(
            pid: 1001,
            bundleId: "com.example.demo",
            bundlePath: "/Applications/Demo.app",
            isTerminated: false
        )
        let copyB = AppLauncherTool.RunningAppMatchCandidate(
            pid: 2002,
            bundleId: "com.example.demo",
            bundlePath: "/Users/dev/Demo.app",
            isTerminated: false
        )

        // Explicit path for Copy B when only Copy A (same bundle ID) is running -> must NOT return Copy A.
        let noneWhenOtherCopyRunning = AppLauncherTool.selectRunningApp(
            from: [copyA],
            bundleId: "com.example.demo",
            appPath: "/Users/dev/Demo.app",
            explicitPath: true,
            canonicalize: { $0 }
        )
        XCTAssertNil(noneWhenOtherCopyRunning)

        // Explicit path for Copy B when both copies are running -> returns Copy B even though Copy A appears first.
        let exactCopyB = AppLauncherTool.selectRunningApp(
            from: [copyA, copyB],
            bundleId: "com.example.demo",
            appPath: "/Users/dev/Demo.app",
            explicitPath: true,
            canonicalize: { $0 }
        )
        XCTAssertEqual(exactCopyB?.pid, 2002)

        // Symlinked explicit path matches canonical path of running bundle.
        let viaSymlink = AppLauncherTool.selectRunningApp(
            from: [copyB],
            bundleId: "com.example.demo",
            appPath: "/Users/dev/DemoLink.app",
            explicitPath: true,
            canonicalize: { $0 == "/Users/dev/DemoLink.app" ? "/Users/dev/Demo.app" : $0 }
        )
        XCTAssertEqual(viaSymlink?.pid, 2002)

        // Non-explicit lookup (e.g. bundle_id) falls back to bundleId when resolved path isn't running.
        let fallbackByBundle = AppLauncherTool.selectRunningApp(
            from: [copyA],
            bundleId: "com.example.demo",
            appPath: "/Users/dev/Demo.app",
            explicitPath: false,
            canonicalize: { $0 }
        )
        XCTAssertEqual(fallbackByBundle?.pid, 1001)
    }
}
