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

public final class InputGuard: @unchecked Sendable {
    public static let shared = InputGuard()
    static let eventTag: Int64 = 0x4e4558434f4d50  // NEXCOMP
    private let lock = NSLock()
    private var detector = EscapeDetector()

    private let tapLock = NSLock()
    private var tap: CFMachPort?
    private var runLoopSource: CFRunLoopSource?
    private var warnedUnavailable = false
    private let customEnsureTap: (() -> Bool)?

    private init() {
        self.customEnsureTap = nil
    }

    init(ensureTap: @escaping () -> Bool) {
        self.customEnsureTap = ensureTap
    }

    /// Whether the double-Esc emergency stop event tap is currently installed and active.
    /// Reading this property attempts to reinstall the tap if it is missing or invalidated.
    public var emergencyStopAvailable: Bool {
        ensureTapInstalled(logFailure: false)
    }

    /// Call once from serve/stdio. The main run loop stays available while tools run.
    public func start() {
        _ = ensureTapInstalled(logFailure: true)
    }

    @discardableResult
    private func ensureTapInstalled(logFailure: Bool) -> Bool {
        if let customEnsureTap {
            return customEnsureTap()
        }

        tapLock.lock()
        if let existing = tap {
            if CFMachPortIsValid(existing) {
                if !CGEvent.tapIsEnabled(tap: existing) {
                    CGEvent.tapEnable(tap: existing, enable: true)
                }
                if CGEvent.tapIsEnabled(tap: existing) {
                    tapLock.unlock()
                    return true
                }
            }
            if let source = runLoopSource {
                CFRunLoopRemoveSource(CFRunLoopGetMain(), source, .commonModes)
                runLoopSource = nil
            }
            CFMachPortInvalidate(existing)
            tap = nil
        }
        tapLock.unlock()

        guard let port = CGEvent.tapCreate(
            tap: .cgSessionEventTap, place: .headInsertEventTap, options: .listenOnly,
            eventsOfInterest: 1 << CGEventType.keyDown.rawValue,
            callback: { _, type, event, _ in
                let monitor = InputGuard.shared
                if type == .keyDown {
                    monitor.keyDown(event)
                } else if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
                    monitor.reenableTap()
                }
                return Unmanaged.passUnretained(event)
            }, userInfo: nil
        ), let source = CFMachPortCreateRunLoopSource(nil, port, 0) else {
            tapLock.lock()
            let shouldWarn = logFailure && !warnedUnavailable
            if shouldWarn { warnedUnavailable = true }
            tapLock.unlock()
            if shouldWarn {
                FileHandle.standardError.write(Data("Double-Esc stop unavailable. Check Accessibility and Input Monitoring permissions.\n".utf8))
            }
            return false
        }

        tapLock.lock()
        if let existing = tap, CFMachPortIsValid(existing) {
            let enabled = CGEvent.tapIsEnabled(tap: existing)
            tapLock.unlock()
            CFMachPortInvalidate(port)
            return enabled
        }
        tap = port
        runLoopSource = source
        warnedUnavailable = false
        CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes)
        CFRunLoopWakeUp(CFRunLoopGetMain())
        CGEvent.tapEnable(tap: port, enable: true)
        let enabled = CGEvent.tapIsEnabled(tap: port)
        tapLock.unlock()
        return enabled
    }

    private func reenableTap() {
        tapLock.lock()
        let port = tap
        tapLock.unlock()
        if let port, CFMachPortIsValid(port) {
            CGEvent.tapEnable(tap: port, enable: true)
        }
    }

    private func keyDown(_ event: CGEvent) {
        recordKeyDown(
            event.getIntegerValueField(.keyboardEventKeycode),
            at: ProcessInfo.processInfo.systemUptime,
            tag: event.getIntegerValueField(.eventSourceUserData),
            repeating: event.getIntegerValueField(.keyboardEventAutorepeat) != 0
        )
    }

    func recordKeyDown(_ code: Int64, at time: TimeInterval, tag: Int64 = 0, repeating: Bool = false) {
        lock.lock()
        defer { lock.unlock() }
        detector.keyDown(code, at: time, tag: tag, repeating: repeating)
    }

    func begin() throws -> Ticket {
        let available = ensureTapInstalled(logFailure: false)
        lock.lock()
        defer { lock.unlock() }
        guard ProcessInfo.processInfo.systemUptime >= detector.blockedUntil else { throw Self.aborted }
        return Ticket(generation: detector.generation, guardRef: self, emergencyStopAvailable: available)
    }

    fileprivate func checkTicket(generation: UInt64) throws {
        lock.lock()
        defer { lock.unlock() }
        guard ProcessInfo.processInfo.systemUptime >= detector.blockedUntil,
              detector.generation == generation else {
            throw Self.aborted
        }
    }

    private static var aborted: ToolError { ToolError("user_aborted", "Input stopped by the user") }

    struct Ticket {
        let generation: UInt64
        let emergencyStopAvailable: Bool
        private let guardRef: InputGuard

        init(generation: UInt64, guardRef: InputGuard = .shared, emergencyStopAvailable: Bool = true) {
            self.generation = generation
            self.guardRef = guardRef
            self.emergencyStopAvailable = emergencyStopAvailable
        }

        func check() throws {
            guard !Task.isCancelled else { throw InputGuard.aborted }
            try guardRef.checkTicket(generation: generation)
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
