import ApplicationServices
import CoreGraphics
import CryptoKit
import Foundation

/// Preview frames for a person watching the bot work (for example on their phone). This is not a tool: it is not in
/// `tools/list`, the model never sees it, it bypasses the write gate and it leaves the snapshot store alone.
///
///   {"id": 7, "method": "frame/capture", "params": {"window_id": 3616, "pid": 812, "max_dimension": 960,
///                                                   "quality": 0.55, "previous_hash": "…"}}
///
/// Preview capture is strictly window-scoped: both positive `pid` and `window_id` are required, and `display_id` is
/// rejected. The result carries `hash`; when it equals `previous_hash` the result is `unchanged: true` with no image,
/// so a poller only pays for frames that changed.
public enum FrameCapture {
    public static let defaultMaxDimension = 960
    public static let defaultQuality = 0.55
    public static let previewContentTimeoutSeconds: Double = 2.0
    public static let previewImageTimeoutSeconds: Double = 2.5

    public static func capture(_ args: ToolArgs) async throws -> JSONValue {
        try await capture(
            args,
            assertNotSelf: { try Apps.assertNotSelf($0) },
            isScreenLocked: { ScreenCapture.isScreenLocked() },
            findWindow: { WindowList.find(windowId: $0) },
            isMinimized: { WindowList.axWindow(pid: $0.pid, windowId: $0.windowId, windowInfo: $0)?.bool(kAXMinimizedAttribute) ?? false },
            captureWindow: { window, isMinimized, maxDimension, quality in
                try await ScreenCapture.capturePreviewWindow(
                    window,
                    isMinimized: isMinimized,
                    maxDimension: maxDimension,
                    quality: quality,
                    contentTimeoutSeconds: previewContentTimeoutSeconds,
                    imageTimeoutSeconds: previewImageTimeoutSeconds
                )
            }
        )
    }

    static func capture(
        _ args: ToolArgs,
        assertNotSelf: (pid_t) throws -> Void,
        isScreenLocked: () -> Bool,
        findWindow: (CGWindowID) -> WindowInfo?,
        isMinimized: (WindowInfo) -> Bool,
        captureWindow: (WindowInfo, Bool, Int, Double) async throws -> CapturedImage
    ) async throws -> JSONValue {
        if Task.isCancelled {
            throw ToolError("user_aborted", "frame capture cancelled")
        }
        if args.has("display_id") {
            throw ToolError.invalid("display_id is not allowed for preview frame capture")
        }
        let maxDimension = min(1600, max(320, try args.int("max_dimension") ?? defaultMaxDimension))
        let quality = min(0.9, max(0.3, try args.double("quality") ?? defaultQuality))
        let previous = try args.string("previous_hash")

        guard let rawPid = try args.int("pid"), rawPid > 0, let pid = pid_t(exactly: rawPid) else {
            throw ToolError.invalid("pid must be a positive integer")
        }
        guard let rawWid = try args.int("window_id"), rawWid > 0, let windowId = CGWindowID(exactly: rawWid) else {
            throw ToolError.invalid("window_id must be a positive integer")
        }

        try assertNotSelf(pid)
        if isScreenLocked() {
            throw ToolError("screen_locked", "the Mac screen is locked")
        }
        guard let window = findWindow(windowId) else {
            throw ToolError("window_not_found", "window \(windowId) no longer exists")
        }
        try assertNotSelf(window.pid)
        guard window.pid == pid else {
            throw ToolError("window_owner_pid_mismatch", "window \(windowId) does not belong to pid \(pid)")
        }
        guard window.isOnScreen else {
            throw ToolError("window_not_visible", "window \(windowId) is not on screen")
        }
        let minimized = isMinimized(window)
        if minimized {
            throw ToolError("window_not_visible", "window \(windowId) is minimized")
        }

        let captured = try await captureWindow(window, minimized, maxDimension, quality)

        if Task.isCancelled {
            throw ToolError("user_aborted", "frame capture cancelled")
        }
        if isScreenLocked() {
            throw ToolError("screen_locked", "the Mac screen is locked")
        }
        guard let refreshed = findWindow(windowId) else {
            throw ToolError("window_not_found", "window \(windowId) no longer exists")
        }
        try assertNotSelf(refreshed.pid)
        guard refreshed.pid == pid else {
            throw ToolError("window_owner_pid_mismatch", "window \(windowId) does not belong to pid \(pid)")
        }
        guard refreshed.isOnScreen && !isMinimized(refreshed) else {
            throw ToolError("window_not_visible", "window \(windowId) is not visible")
        }
        guard captured.width > 0 && captured.height > 0 && !captured.jpeg.isEmpty else {
            throw ToolError("encoding_failed", "preview frame is empty")
        }

        // Preview frames must never overwrite SnapshotStore input geometries.
        return encodeFrameResponse(image: captured, frame: window.bounds, previousHash: previous)
    }

    /// Internal whole-display frame capture helper. Kept separate from `capture(_:)` and not reachable from `Wire.handle`.
    static func captureDisplayFrame(
        displayId: CGDirectDisplayID? = nil,
        maxDimension: Int = defaultMaxDimension,
        quality: Double = defaultQuality,
        previousHash: String? = nil,
        isScreenLocked: () -> Bool = { ScreenCapture.isScreenLocked() },
        captureDisplay: (CGDirectDisplayID?, Int, Double) async throws -> (image: CapturedImage, bounds: CGRect) = { display, maxDim, qual in
            let shot = try await ScreenCapture.captureDisplay(
                displayId: display,
                maxDimension: maxDim,
                quality: qual,
                contentTimeoutSeconds: FrameCapture.previewContentTimeoutSeconds,
                imageTimeoutSeconds: FrameCapture.previewImageTimeoutSeconds
            )
            return (shot.image, shot.bounds)
        }
    ) async throws -> JSONValue {
        if Task.isCancelled {
            throw ToolError("user_aborted", "frame capture cancelled")
        }
        if isScreenLocked() {
            throw ToolError("screen_locked", "the Mac screen is locked")
        }
        let clampedMaxDimension = min(1600, max(320, maxDimension))
        let clampedQuality = min(0.9, max(0.3, quality))
        let shot = try await captureDisplay(displayId, clampedMaxDimension, clampedQuality)
        if Task.isCancelled {
            throw ToolError("user_aborted", "frame capture cancelled")
        }
        if isScreenLocked() {
            throw ToolError("screen_locked", "the Mac screen is locked")
        }
        return encodeFrameResponse(image: shot.image, frame: shot.bounds, previousHash: previousHash)
    }

    private static func encodeFrameResponse(image: CapturedImage, frame: CGRect, previousHash: String?) -> JSONValue {
        let hash = SHA256.hash(data: image.jpeg).prefix(12).map { String(format: "%02x", $0) }.joined()
        func finiteNum(_ v: CGFloat) -> JSONValue {
            let d = Double(v)
            return d.isFinite ? .double(d) : .int(0)
        }
        var out: [String: JSONValue] = [
            "hash": .string(hash),
            "unchanged": .bool(hash == previousHash),
            "width": .int(image.width),
            "height": .int(image.height),
            "frame": ["x": finiteNum(frame.minX), "y": finiteNum(frame.minY),
                      "width": finiteNum(frame.width), "height": finiteNum(frame.height)],
            "captured_at": .int(Int(Date().timeIntervalSince1970 * 1000)),
        ]
        if hash != previousHash {
            out["mime_type"] = "image/jpeg"
            out["jpeg"] = .string(image.jpeg.base64EncodedString())
        }
        return .object(out)
    }
}
