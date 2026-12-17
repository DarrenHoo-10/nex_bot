// Portions adapted from Freefall (MIT, Copyright (c) 2026 Walid Boulanouar)
import CoreGraphics
import Foundation

enum PointerButton: String {
    case left, right, middle

    init(_ args: ToolArgs) throws {
        guard let button = try Self(rawValue: args.string("button") ?? "left") else {
            throw ToolError.invalid("button must be left, right or middle")
        }
        self = button
    }

    var events: (down: CGEventType, drag: CGEventType, up: CGEventType, button: CGMouseButton) {
        switch self {
        case .left: return (.leftMouseDown, .leftMouseDragged, .leftMouseUp, .left)
        case .right: return (.rightMouseDown, .rightMouseDragged, .rightMouseUp, .right)
        case .middle: return (.otherMouseDown, .otherMouseDragged, .otherMouseUp, .center)
        }
    }
}

/// Generate one event at a time. The final drag sample and release are both at the endpoint.
struct DragPath: Sequence {
    struct Sample {
        let type: CGEventType
        let point: CGPoint
        let offsetMs: Double
    }

    let start: CGPoint
    let end: CGPoint
    let button: PointerButton
    let duration: Int
    let steps: Int

    func makeIterator() -> AnyIterator<Sample> {
        var index = 0
        return AnyIterator {
            guard index <= steps + 1 else { return nil }
            defer { index += 1 }
            if index == 0 { return Sample(type: button.events.down, point: start, offsetMs: 0) }
            if index > steps { return Sample(type: button.events.up, point: end, offsetMs: Double(duration)) }
            let t = Double(index) / Double(steps)
            let p = CGPoint(x: start.x + (end.x - start.x) * t, y: start.y + (end.y - start.y) * t)
            return Sample(type: button.events.drag, point: p, offsetMs: Double(duration) * t)
        }
    }
}

struct UnicodeChunks: Sequence {
    let text: String
    let paced: Bool

    func makeIterator() -> AnyIterator<[UInt16]> {
        let scalars = text.unicodeScalars
        var next = scalars.startIndex
        return AnyIterator {
            var chunk = [UInt16]()
            while next != scalars.endIndex {
                let scalar = scalars[next]
                // Never separate the two UTF-16 units of a supplementary scalar.
                guard chunk.count + scalar.utf16.count <= 20 else { break }
                chunk.append(contentsOf: scalar.utf16)
                next = scalars.index(after: next)
                if paced { break }
            }
            return chunk.isEmpty ? nil : chunk
        }
    }
}

/// One private source per gesture. A process target never posts to the HID stream.
final class InputEvents {
    private let target: InputTarget
    private let source: CGEventSource
    private let flags: CGEventFlags
    private var sent = false

    private init(_ target: InputTarget, flags: CGEventFlags) throws {
        guard CGPreflightPostEventAccess() else {
            throw ToolError("permission_denied", "Accessibility permission is required to post events")
        }
        guard let source = CGEventSource(stateID: .privateState) else {
            throw ToolError("internal_error", "Cannot create a private event source")
        }
        source.userData = InputGuard.eventTag
        source.localEventsSuppressionInterval = 0
        self.source = source
        self.target = target
        self.flags = flags
    }

    static func run(_ target: InputTarget, flags: CGEventFlags = [],
                    _ action: (InputEvents) async throws -> Void) async throws -> ToolResult {
        let events = try InputEvents(target, flags: flags)
        let result = inputResult(target.via)
        do {
            try await action(events)
            return result
        } catch var error as ToolError {
            if events.sent {
                error.completion = 2
                error.structured = result.structured
            }
            throw error
        }
    }

    private func post(_ event: CGEvent) {
        event.setIntegerValueField(.eventSourceUserData, value: InputGuard.eventTag)
        event.flags = flags
        if target.background, let window = target.window {
            EventStamp.stamp(event, window: window)
            event.postToPid(window.pid)
        } else {
            event.post(tap: .cghidEventTap)
        }
        sent = true
    }

    private func mouse(_ type: CGEventType, _ point: CGPoint, _ button: PointerButton, count: Int = 1) throws -> CGEvent {
        guard let event = CGEvent(mouseEventSource: source, mouseType: type,
                                  mouseCursorPosition: point, mouseButton: button.events.button) else {
            throw ToolError("internal_error", "Cannot create mouse event")
        }
        event.setIntegerValueField(.mouseEventClickState, value: Int64(count))
        return event
    }

    func click(at point: CGPoint, button: PointerButton, count: Int) async throws {
        for n in 1...count {
            if n > 1 { try await target.ticket.pause(ms: 80) }
            let down = try mouse(button.events.down, point, button, count: n)
            let up = try mouse(button.events.up, point, button, count: n)
            try target.checkDestination(at: point)
            post(down)
            post(up)
        }
    }

    func drag(_ path: DragPath) async throws {
        // Allocate release before pressing, then release at the last delivered location on any exit.
        let release = try mouse(path.button.events.up, path.start, path.button)
        var held = false
        defer { if held { post(release) } }
        try target.checkDestination(at: path.start)
        try target.checkDestination(at: path.end)
        let start = ProcessInfo.processInfo.systemUptime
        for sample in path {
            let elapsed = (ProcessInfo.processInfo.systemUptime - start) * 1000
            try await target.ticket.pause(ms: sample.offsetMs - elapsed)
            if sample.type == path.button.events.up {
                release.location = sample.point
                post(release)
                held = false
            } else {
                if !target.background, let window = target.window, Apps.frontmost?.processIdentifier != window.pid {
                    throw ToolError("timeout", "Target lost focus during drag")
                }
                if target.window == nil {
                    try target.checkDestination(at: sample.point)
                }
                let event = try mouse(sample.type, sample.point, path.button)
                post(event)
                release.location = sample.point
                held = true
            }
        }
    }

    func move(to point: CGPoint) throws {
        let event = try mouse(.mouseMoved, point, .left, count: 0)
        try target.checkDestination(at: point)
        guard !target.background, CGWarpMouseCursorPosition(point) == .success else {
            throw ToolError("internal_error", "Could not move cursor")
        }
        post(event)
    }

    func scroll(at point: CGPoint, dx: Int32, dy: Int32) throws {
        guard let event = CGEvent(scrollWheelEvent2Source: source, units: .line, wheelCount: 2,
                                  wheel1: dy, wheel2: dx, wheel3: 0) else {
            throw ToolError("internal_error", "Cannot create scroll event")
        }
        event.location = point
        try target.checkDestination(at: point)
        post(event)
    }

    func key(_ code: CGKeyCode, unicode: [UInt16]? = nil) throws {
        guard let down = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: true),
              let up = CGEvent(keyboardEventSource: source, virtualKey: code, keyDown: false) else {
            throw ToolError("internal_error", "Cannot create key events")
        }
        if let unicode {
            unicode.withUnsafeBufferPointer { buffer in
                down.keyboardSetUnicodeString(stringLength: buffer.count, unicodeString: buffer.baseAddress)
                up.keyboardSetUnicodeString(stringLength: buffer.count, unicodeString: buffer.baseAddress)
            }
        }
        // Flags carry the modifiers. No physical modifier keys are left held between events.
        try target.checkDestination()
        post(down)
        post(up)
    }

    func type(_ text: String, delay: Int) async throws {
        for (index, chunk) in UnicodeChunks(text: text, paced: delay > 0).enumerated() {
            if index > 0 { try await target.ticket.pause(ms: Double(delay)) }
            try key(0, unicode: chunk)
        }
    }
}
