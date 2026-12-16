import AppKit
import Carbon.HIToolbox

/// The generation also invalidates long-running writes that outlive the cooldown.
struct EscapeDetector {
    private var lastEscape: TimeInterval?
    private(set) var generation: UInt64 = 0
    private(set) var blockedUntil: TimeInterval = 0

    mutating func keyDown(_ code: Int64, at time: TimeInterval, tag: Int64, repeating: Bool) {
        guard code == kVK_Escape, tag != InputGuard.eventTag, !repeating else { return }
        if let lastEscape, (0...1).contains(time - lastEscape) {
            generation &+= 1
            blockedUntil = time + 3
            self.lastEscape = nil
        } else {
            lastEscape = time
        }
    }
}

public final class InputGuard {
    public static let shared = InputGuard()
    static let eventTag: Int64 = 0x4e4558434f4d50  // NEXCOMP
    private let lock = NSLock()
    private var detector = EscapeDetector()
    private var tap: CFMachPort?

    private init() {}

    /// Call once from serve/stdio. The main run loop stays available while tools run.
    public func start() {
        if !Thread.isMainThread {
            DispatchQueue.main.async { self.start() }
            return
        }
        guard tap == nil else { return }
        guard let port = CGEvent.tapCreate(
            tap: .cgSessionEventTap, place: .headInsertEventTap, options: .listenOnly,
            eventsOfInterest: 1 << CGEventType.keyDown.rawValue,
            callback: { _, type, event, _ in
                let monitor = InputGuard.shared
                if type == .keyDown {
                    monitor.keyDown(event)
                } else if let tap = monitor.tap {
                    CGEvent.tapEnable(tap: tap, enable: true)
                }
                return Unmanaged.passUnretained(event)
            }, userInfo: nil
        ), let source = CFMachPortCreateRunLoopSource(nil, port, 0) else {
            FileHandle.standardError.write(Data("Double-Esc stop unavailable. Check Accessibility and Input Monitoring permissions.\n".utf8))
            return
        }
        tap = port
        CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes)
        CGEvent.tapEnable(tap: port, enable: true)
    }

    private func keyDown(_ event: CGEvent) {
        lock.lock()
        defer { lock.unlock() }
        detector.keyDown(event.getIntegerValueField(.keyboardEventKeycode),
                         at: ProcessInfo.processInfo.systemUptime,
                         tag: event.getIntegerValueField(.eventSourceUserData),
                         repeating: event.getIntegerValueField(.keyboardEventAutorepeat) != 0)
    }

    func begin() throws -> Ticket {
        lock.lock()
        defer { lock.unlock() }
        guard ProcessInfo.processInfo.systemUptime >= detector.blockedUntil else { throw Self.aborted }
        return Ticket(generation: detector.generation)
    }

    private static var aborted: ToolError { ToolError("user_aborted", "Input stopped by the user") }

    struct Ticket {
        let generation: UInt64

        func check() throws {
            guard !Task.isCancelled, try InputGuard.shared.begin().generation == generation else {
                throw InputGuard.aborted
            }
        }

        func pause(ms: Double) async throws {
            let end = ProcessInfo.processInfo.systemUptime + ms / 1000
            while true {
                try check()
                let remaining = end - ProcessInfo.processInfo.systemUptime
                if remaining <= 0 { return }
                do { try await Task.sleep(nanoseconds: UInt64(min(remaining, 0.02) * 1e9)) }
                catch { throw InputGuard.aborted }
            }
        }
    }
}
