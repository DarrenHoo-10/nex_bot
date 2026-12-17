import AppKit
import CoreGraphics
import Foundation

public struct DisplayDescriptor: Sendable {
    public let displayId: CGDirectDisplayID
    public let bounds: CGRect
    public let scaleFactor: Double
    public let isMain: Bool

    public var json: JSONValue {
        [
            "display_id": .int(Int(displayId)),
            "bounds": .rect(bounds),
            "scale_factor": DisplayAndCursor.compactNumber(scaleFactor),
            "is_main": .bool(isMain),
        ]
    }
}

public struct ScreenSizeReport: Sendable {
    public let width: Double
    public let height: Double
    public let scaleFactor: Double
    public let displays: [DisplayDescriptor]

    public var json: JSONValue {
        [
            "width": DisplayAndCursor.compactNumber(width),
            "height": DisplayAndCursor.compactNumber(height),
            "scale_factor": DisplayAndCursor.compactNumber(scaleFactor),
            "displays": .array(displays.map(\.json)),
        ]
    }

    public var summaryText: String {
        let mainDesc = "\(DisplayAndCursor.formatNum(width))x\(DisplayAndCursor.formatNum(height)) @\(DisplayAndCursor.formatNum(scaleFactor))x"
        if displays.count <= 1 {
            return "\(mainDesc) (1 display)"
        }
        return "\(mainDesc) (\(displays.count) displays)"
    }
}

public enum DisplayAndCursor {
    static func compactNumber(_ value: Double) -> JSONValue {
        guard value.isFinite else { return .int(0) }
        let scaled = value * 100
        let rounded = scaled.isFinite ? (scaled.rounded() / 100) : value.rounded()
        guard rounded.isFinite else { return .int(0) }
        if rounded == rounded.rounded(), abs(rounded) < 9.0e15, let exact = Int(exactly: rounded) {
            return .int(exact)
        }
        return .double(rounded)
    }

    static func formatNum(_ value: Double) -> String {
        guard value.isFinite else { return "0" }
        let scaled = value * 100
        let rounded = scaled.isFinite ? (scaled.rounded() / 100) : value.rounded()
        if rounded.isFinite, rounded == rounded.rounded(), let exact = Int(exactly: rounded) {
            return "\(exact)"
        }
        return String(format: "%.2f", value)
    }

    public static func screenSize() async -> ScreenSizeReport {
        let scaleMap: [CGDirectDisplayID: Double] = await MainActor.run {
            var map: [CGDirectDisplayID: Double] = [:]
            for screen in NSScreen.screens {
                if let num = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber {
                    map[num.uint32Value] = Double(screen.backingScaleFactor)
                }
            }
            return map
        }

        let mainId = CGMainDisplayID()
        var displayIds = [CGDirectDisplayID](repeating: 0, count: 32)
        var count: UInt32 = 0
        let err = CGGetActiveDisplayList(UInt32(displayIds.count), &displayIds, &count)
        var ids: [CGDirectDisplayID] = err == .success && count > 0 ? Array(displayIds.prefix(Int(count))) : [mainId]
        if !ids.contains(mainId) {
            ids.insert(mainId, at: 0)
        }

        let descriptors: [DisplayDescriptor] = ids.map { id in
            let bounds = CGDisplayBounds(id)
            let scale = scaleMap[id] ?? fallbackScaleFactor(for: id)
            return DisplayDescriptor(displayId: id, bounds: bounds, scaleFactor: scale, isMain: id == mainId)
        }
        let mainDesc = descriptors.first(where: \.isMain)
            ?? DisplayDescriptor(displayId: mainId, bounds: CGDisplayBounds(mainId), scaleFactor: fallbackScaleFactor(for: mainId), isMain: true)

        return ScreenSizeReport(
            width: Double(mainDesc.bounds.width),
            height: Double(mainDesc.bounds.height),
            scaleFactor: mainDesc.scaleFactor,
            displays: descriptors
        )
    }

    private static func fallbackScaleFactor(for displayId: CGDirectDisplayID) -> Double {
        if let mode = CGDisplayCopyDisplayMode(displayId), mode.width > 0 {
            return max(1.0, Double(mode.pixelWidth) / Double(mode.width))
        }
        return 1.0
    }

    /// Current pointer location in Quartz global points (top-left origin of main display).
    public static func cursorPosition() async -> CGPoint {
        if let event = CGEvent(source: nil) {
            return event.location
        }
        let mainHeight = Double(CGDisplayBounds(CGMainDisplayID()).height)
        return await MainActor.run {
            let p = NSEvent.mouseLocation
            return CGPoint(x: p.x, y: mainHeight - Double(p.y))
        }
    }
}
