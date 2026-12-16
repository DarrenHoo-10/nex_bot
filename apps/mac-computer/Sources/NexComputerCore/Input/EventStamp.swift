import CoreGraphics
import Darwin
import Foundation

/// Fields WindowServer stamps on events it routes itself. `postToPid` skips that routing, so AppKit in the
/// target process sees a window number of 0 and drops pointer events unless we stamp them ourselves.
enum EventStamp {
    /// The window number AppKit reads into `NSEvent.windowNumber`.
    static let windowNumber = CGEventField(rawValue: 51)!
    /// kCGMouseEventWindowUnderMousePointer and ...ThatCanHandleThisEvent.
    static let windowUnderPointer = CGEventField(rawValue: 91)!
    static let windowThatCanHandle = CGEventField(rawValue: 92)!

    private typealias SetWindowLocation = @convention(c) (CGEvent, CGPoint) -> Void

    /// `CGEventSetWindowLocation` is not public. Without it AppKit derives `locationInWindow` from the
    /// screen point as if the window sat at the origin, so the event misses its view.
    private static let setWindowLocation: SetWindowLocation? = {
        guard let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGEventSetWindowLocation") else { return nil }
        return unsafeBitCast(symbol, to: SetWindowLocation.self)
    }()

    /// macOS 27 reads the stamp as a window-local point (top-left origin). Earlier releases expect the
    /// screen point. Only macOS 27 has been verified.
    private static let windowLocal = ProcessInfo.processInfo.operatingSystemVersion.majorVersion >= 27

    static var canStampLocation: Bool { setWindowLocation != nil }

    static func stamp(_ event: CGEvent, window: WindowInfo) {
        let id = Int64(window.windowId)
        event.setIntegerValueField(windowNumber, value: id)
        guard event.type != .keyDown, event.type != .keyUp, event.type != .flagsChanged else { return }
        event.setIntegerValueField(windowUnderPointer, value: id)
        event.setIntegerValueField(windowThatCanHandle, value: id)
        let point = event.location
        let stamped = windowLocal
            ? CGPoint(x: point.x - window.bounds.minX, y: point.y - window.bounds.minY)
            : point
        setWindowLocation?(event, stamped)
    }
}
