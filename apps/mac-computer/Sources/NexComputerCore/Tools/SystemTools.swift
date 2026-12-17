import AppKit
import CoreGraphics

/// System tools (owner: infra area): check_permissions, get_screen_size, get_cursor_position,
/// list_apps, launch_app, bring_to_front, set_window_frame, clipboard_read, clipboard_write.
public enum SystemTools {
    public static var all: [ToolSpec] {
        [
            checkPermissions,
            getScreenSize,
            getCursorPosition,
            listApps,
            launchApp,
            bringToFront,
            setWindowFrame,
            clipboardRead,
            clipboardWrite,
        ]
    }

    static let checkPermissions = ToolSpec(
        name: "check_permissions",
        description: "Report Accessibility and Screen Recording status for this nex-computer process, including a live ScreenCaptureKit probe (`screen_recording_capturable`). `prompt:true` raises the system prompts for missing grants.",
        inputSchema: Schema.object([
            "prompt": Schema.bool("Raise the system permission prompts for missing grants. Default false."),
        ]),
        isWrite: false
    ) { args in
        let prompt = try args.bool("prompt") ?? false
        let status = await PermissionsProbe.check(prompt: prompt)
        var s: [String: JSONValue] = [
            "accessibility": .bool(status.accessibility),
            "screen_recording": .bool(status.screenRecording),
            "screen_recording_capturable": .bool(status.screenRecordingCapturable),
            "emergency_stop_available": .bool(status.emergencyStopAvailable),
            "bundle_id": .from(Bundle.main.bundleIdentifier),
            "pid": .int(Int(ProcessInfo.processInfo.processIdentifier)),
            "executable": .string(Bundle.main.executablePath ?? CommandLine.arguments[0]),
            "version": .string(NexComputer.version),
        ]
        if let err = status.probeError {
            s["screen_recording_probe_error"] = .string(err)
        }
        return .ok(
            "accessibility=\(status.accessibility) screen_recording=\(status.screenRecording) screen_recording_capturable=\(status.screenRecordingCapturable)",
            structured: .object(s)
        )
    }

    static let getScreenSize = ToolSpec(
        name: "get_screen_size",
        description: "Return main display logical size (points) and scale factor, plus all active displays with Quartz global bounds.",
        inputSchema: Schema.object([:]),
        isWrite: false
    ) { _ in
        let report = await DisplayAndCursor.screenSize()
        return .ok(report.summaryText, structured: report.json)
    }

    static let getCursorPosition = ToolSpec(
        name: "get_cursor_position",
        description: "Return the current mouse cursor position in Quartz global points (top-left origin of main display).",
        inputSchema: Schema.object([:]),
        isWrite: false
    ) { _ in
        let p = await DisplayAndCursor.cursorPosition()
        let x = DisplayAndCursor.compactNumber(Double(p.x))
        let y = DisplayAndCursor.compactNumber(Double(p.y))
        return .ok(
            "x=\(DisplayAndCursor.formatNum(Double(p.x))) y=\(DisplayAndCursor.formatNum(Double(p.y)))",
            structured: ["x": x, "y": y]
        )
    }

    static let listApps = ToolSpec(
        name: "list_apps",
        description: "List running regular macOS apps plus installed-but-not-running apps from standard Applications directories. Running apps appear first.",
        inputSchema: Schema.object([:]),
        isWrite: false
    ) { _ in
        let entries = await AppCatalog.listApps()
        let lines = entries.map(\.textLine)
        let text = lines.isEmpty ? "(no apps found)" : lines.joined(separator: "\n")
        return .ok(text, structured: ["apps": .array(entries.map(\.json))])
    }

    static let launchApp = ToolSpec(
        name: "launch_app",
        description: "Launch a macOS app in the background (without taking foreground focus) and wait up to 8s for its first window. If already running (and neither urls nor creates_new_application_instance is set), returns its current windows directly.",
        inputSchema: Schema.object([
            "bundle_id": Schema.string("App bundle identifier, e.g. com.apple.calculator. Preferred over name/path."),
            "name": Schema.string("App display name or absolute path to a .app bundle."),
            "path": Schema.string("Absolute path to a .app bundle."),
            "launch_path": Schema.string("Alias for path: absolute path to a .app bundle."),
            "urls": Schema.strings("Optional http/https URLs or existing local file/folder paths to open with the app."),
            "creates_new_application_instance": Schema.bool("Force a new app instance even if already running. Default false."),
        ]),
        isWrite: true
    ) { args in
        let bundleId = try args.string("bundle_id")
        let name = try args.string("name")
        let path = try args.string("path") ?? args.string("launch_path")
        let urls = try args.strings("urls")
        let createsNew = try args.bool("creates_new_application_instance") ?? false
        return try await AppLauncherTool.launch(
            bundleId: bundleId,
            name: name,
            path: path,
            urls: urls,
            createsNewInstance: createsNew
        )
    }

    static let bringToFront = ToolSpec(
        name: "bring_to_front",
        description: "Activate an application, unminimize and raise the specified window (if given), and verify it becomes frontmost.",
        inputSchema: Schema.object([
            "pid": Schema.int("Process ID of the application to bring to front."),
            "window_id": Schema.int("Optional CGWindowID to unminimize, raise, and verify as focused/front."),
            "target": Schema.anyObject("Alternative form: {kind:'window', pid, window_id}."),
        ]),
        isWrite: true
    ) { args in
        let target = try args.object("target")
        if let kind = try target?.string("kind"), kind != "window" {
            throw ToolError.invalid("target.kind must be window for bring_to_front")
        }
        if let scope = try args.string("scope"), scope != "window" {
            throw ToolError.invalid("scope must be window for bring_to_front")
        }
        let targetPid = try target?.int("pid")
        let topPid = try args.int("pid")
        if let targetPid, let topPid, targetPid != topPid {
            throw ToolError.invalid("conflicting pid between target.pid (\(targetPid)) and pid (\(topPid))")
        }
        let targetWid = try target?.int("window_id")
        let topWid = try args.int("window_id")
        if let targetWid, let topWid, targetWid != topWid {
            throw ToolError.invalid("conflicting window_id between target.window_id (\(targetWid)) and window_id (\(topWid))")
        }
        guard let pidVal = targetPid ?? topPid else {
            throw ToolError.invalid("`pid` is required")
        }
        guard pidVal > 0, let pid32 = pid_t(exactly: pidVal) else {
            throw ToolError.invalid("`pid` must be positive")
        }
        let wid: CGWindowID?
        if let widVal = targetWid ?? topWid {
            guard widVal > 0, let wid32 = CGWindowID(exactly: widVal) else {
                throw ToolError.invalid("`window_id` must be positive")
            }
            wid = wid32
        } else {
            wid = nil
        }
        return try await WindowControl.bringToFront(pid: pid32, windowId: wid)
    }

    static let setWindowFrame = ToolSpec(
        name: "set_window_frame",
        description: "Move and resize a top-level window in Quartz global points via Accessibility, verify within 2pt, and return the actual frame. Refuses full-screen windows.",
        inputSchema: Schema.object([
            "pid": Schema.int("Process ID owning the window."),
            "window_id": Schema.int("CGWindowID from list_windows."),
            "target": Schema.anyObject("Alternative form: {kind:'window', pid, window_id}."),
            "x": Schema.number("New left edge in Quartz global points."),
            "y": Schema.number("New top edge in Quartz global points."),
            "width": Schema.number("New width in points (>= 1)."),
            "height": Schema.number("New height in points (>= 1)."),
        ], required: ["x", "y", "width", "height"]),
        isWrite: true
    ) { args in
        let resolved = try TargetResolver.resolve(args, allowDesktop: false)
        guard case .window(let pid, let wid) = resolved else {
            throw ToolError.invalid("set_window_frame requires a window target (pid + window_id)")
        }
        let x = try args.requireDouble("x")
        let y = try args.requireDouble("y")
        let width = try args.requireDouble("width")
        let height = try args.requireDouble("height")
        let rect = CGRect(x: x, y: y, width: width, height: height)
        try WindowControl.validateTargetFrame(rect)
        return try await WindowControl.setWindowFrame(pid: pid, windowId: wid, targetFrame: rect)
    }

    static let clipboardRead = ToolSpec(
        name: "clipboard_read",
        description: "Read available macOS clipboard types and optionally plain text (default true; truncated above 20000 chars).",
        inputSchema: Schema.object([
            "include_text": Schema.bool("Include plain text content if available. Default true."),
        ]),
        isWrite: false
    ) { args in
        let includeText = try args.bool("include_text") ?? true
        return await Clipboard.read(includeText: includeText)
    }

    static let clipboardWrite = ToolSpec(
        name: "clipboard_write",
        description: "Replace the system clipboard with exactly one of plain text, an image file, or a file URL (image_path/file_path must be existing absolute paths).",
        inputSchema: Schema.object([
            "text": Schema.string("Plain text to place on the clipboard."),
            "image_path": Schema.string("Absolute path to an existing local image file."),
            "file_path": Schema.string("Absolute path to an existing local file or folder to place as a file URL."),
        ]),
        isWrite: true
    ) { args in
        let text = try args.string("text")
        let imagePath = try args.string("image_path")
        let filePath = try args.string("file_path")
        return try await Clipboard.write(text: text, imagePath: imagePath, filePath: filePath)
    }
}
