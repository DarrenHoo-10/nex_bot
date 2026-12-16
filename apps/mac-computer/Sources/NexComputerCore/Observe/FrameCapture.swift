import CoreGraphics
import CryptoKit
import Foundation

/// Preview frames for a person watching the bot work (for example on their phone). This is not a tool: it is not in
/// `tools/list`, the model never sees it, it bypasses the write gate and it leaves the snapshot store alone.
///
///   {"id": 7, "method": "frame/capture", "params": {"window_id": 3616, "pid": 812, "max_dimension": 960,
///                                                   "quality": 0.55, "previous_hash": "…"}}
///
/// Without `window_id` it captures a display (`display_id`, default main). The result carries `hash`; when it equals
/// `previous_hash` the result is `unchanged: true` with no image, so a poller only pays for frames that changed.
public enum FrameCapture {
    public static let defaultMaxDimension = 960
    public static let defaultQuality = 0.55

    public static func capture(_ args: ToolArgs) async throws -> JSONValue {
        let maxDimension = min(1600, max(320, try args.int("max_dimension") ?? defaultMaxDimension))
        let quality = min(0.9, max(0.3, try args.double("quality") ?? defaultQuality))
        let previous = try args.string("previous_hash")
        let image: CapturedImage
        let frame: CGRect
        if args.has("window_id") {
            guard let raw = try args.int("window_id"), let windowId = CGWindowID(exactly: raw) else {
                throw ToolError.invalid("window_id must be a window number")
            }
            if ScreenCapture.isScreenLocked() {
                throw ToolError("screen_locked", "the Mac screen is locked")
            }
            guard let window = WindowList.find(windowId: windowId) else {
                throw ToolError("window_not_found", "window \(windowId) no longer exists")
            }
            if let pid = try args.int("pid"), pid != Int(window.pid) {
                throw ToolError.invalid("window \(windowId) does not belong to pid \(pid)")
            }
            guard let captured = try await ScreenCapture.captureWindow(window, maxDimension: maxDimension, quality: quality) else {
                throw ToolError("window_not_visible", "window \(windowId) cannot be captured now (minimized or on another Space)")
            }
            image = captured
            frame = window.bounds
        } else {
            var display: CGDirectDisplayID?
            if let raw = try args.int("display_id") {
                guard let id = CGDirectDisplayID(exactly: raw) else { throw ToolError.invalid("display_id is out of range") }
                display = id
            }
            if ScreenCapture.isScreenLocked() {
                throw ToolError("screen_locked", "the Mac screen is locked")
            }
            let shot = try await ScreenCapture.captureDisplay(displayId: display, maxDimension: maxDimension, quality: quality)
            image = shot.image
            frame = shot.bounds
        }
        let hash = SHA256.hash(data: image.jpeg).prefix(12).map { String(format: "%02x", $0) }.joined()
        var out: [String: JSONValue] = [
            "hash": .string(hash),
            "unchanged": .bool(hash == previous),
            "width": .int(image.width),
            "height": .int(image.height),
            "frame": ["x": .double(frame.minX), "y": .double(frame.minY),
                      "width": .double(frame.width), "height": .double(frame.height)],
            "captured_at": .int(Int(Date().timeIntervalSince1970 * 1000)),
        ]
        if hash != previous {
            out["mime_type"] = "image/jpeg"
            out["jpeg"] = .string(image.jpeg.base64EncodedString())
        }
        return .object(out)
    }
}
