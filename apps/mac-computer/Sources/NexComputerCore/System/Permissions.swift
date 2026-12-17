import ApplicationServices
import CoreGraphics
import Foundation
import ScreenCaptureKit

public struct PermissionStatus: Sendable {
    public let accessibility: Bool
    public let screenRecording: Bool
    public let screenRecordingCapturable: Bool
    public let probeError: String?
    public let emergencyStopAvailable: Bool

    public init(
        accessibility: Bool,
        screenRecording: Bool,
        screenRecordingCapturable: Bool,
        probeError: String? = nil,
        emergencyStopAvailable: Bool = false
    ) {
        self.accessibility = accessibility
        self.screenRecording = screenRecording
        self.screenRecordingCapturable = screenRecordingCapturable
        self.probeError = probeError
        self.emergencyStopAvailable = emergencyStopAvailable
    }
}

public enum PermissionsProbe {
    /// Checks Accessibility and Screen Recording permissions, plus a live ScreenCaptureKit probe when allowed.
    /// When `screen_recording` preflight is false and `prompt` is false, skips calling SCShareableContent so a
    /// read-only check never raises the system Screen Recording prompt.
    public static func check(prompt: Bool, probeTimeoutSeconds: Double = 3.0) async -> PermissionStatus {
        let ax = AXPermission.check(prompt: prompt)
        var screen = CGPreflightScreenCaptureAccess()
        if prompt && !screen {
            screen = CGRequestScreenCaptureAccess()
        }
        let emergencyStop = InputGuard.shared.emergencyStopAvailable
        guard screen || prompt else {
            return PermissionStatus(
                accessibility: ax,
                screenRecording: false,
                screenRecordingCapturable: false,
                emergencyStopAvailable: emergencyStop
            )
        }
        let (capturable, probeError) = await probeScreenCaptureKit(timeoutSeconds: probeTimeoutSeconds)
        return PermissionStatus(
            accessibility: ax,
            screenRecording: screen || capturable,
            screenRecordingCapturable: capturable,
            probeError: probeError,
            emergencyStopAvailable: emergencyStop
        )
    }

    private struct ProbeOutcome: Sendable {
        let capturable: Bool
        let error: String?
    }

    private final class OnceResume<T: Sendable>: @unchecked Sendable {
        private let lock = NSLock()
        private var continuation: CheckedContinuation<T, Never>?
        private var pendingValue: T?
        private var finished = false
        private var cancelHooks: [@Sendable () -> Void] = []

        func installOrComplete(_ cont: CheckedContinuation<T, Never>) -> Bool {
            lock.lock()
            if finished, let value = pendingValue {
                pendingValue = nil
                lock.unlock()
                cont.resume(returning: value)
                return true
            }
            continuation = cont
            lock.unlock()
            return false
        }

        func addCancelHook(_ hook: @escaping @Sendable () -> Void) {
            lock.lock()
            if finished {
                lock.unlock()
                hook()
                return
            }
            cancelHooks.append(hook)
            lock.unlock()
        }

        func finish(with value: T) {
            lock.lock()
            guard !finished else {
                lock.unlock()
                return
            }
            finished = true
            let cont = continuation
            continuation = nil
            let hooks = cancelHooks
            cancelHooks.removeAll()
            if cont == nil {
                pendingValue = value
            }
            lock.unlock()

            for hook in hooks { hook() }
            cont?.resume(returning: value)
        }
    }

    /// Awaits a callback-based system operation with a hard timeout that returns immediately on timeout or task
    /// cancellation without waiting for a hung underlying callback to settle.
    static func awaitBounded<T: Sendable>(
        seconds: Double,
        timeoutResult: T,
        cancelledResult: T? = nil,
        start: @escaping @Sendable (@escaping @Sendable (T) -> Void) -> Void
    ) async -> T {
        if Task.isCancelled {
            return cancelledResult ?? timeoutResult
        }
        let state = OnceResume<T>()
        let clamped = max(seconds, 0.05)

        return await withTaskCancellationHandler {
            await withCheckedContinuation { (cont: CheckedContinuation<T, Never>) in
                if state.installOrComplete(cont) {
                    return
                }
                let timerTask = Task.detached {
                    let ns = UInt64(clamped * 1_000_000_000)
                    do {
                        try await Task.sleep(nanoseconds: ns)
                        state.finish(with: timeoutResult)
                    } catch {
                        // Timer cancelled after completion or parent task cancellation.
                    }
                }
                state.addCancelHook {
                    timerTask.cancel()
                }
                if Task.isCancelled {
                    state.finish(with: cancelledResult ?? timeoutResult)
                    return
                }
                start { value in
                    state.finish(with: value)
                }
            }
        } onCancel: {
            state.finish(with: cancelledResult ?? timeoutResult)
        }
    }

    /// Performs a live SCShareableContent probe with a truly bounded timeout (never blocked by a hung XPC call).
    public static func probeScreenCaptureKit(timeoutSeconds: Double = 3.0) async -> (Bool, String?) {
        let outcome = await awaitBounded(
            seconds: timeoutSeconds,
            timeoutResult: ProbeOutcome(capturable: false, error: "SCShareableContent probe timed out"),
            cancelledResult: ProbeOutcome(capturable: false, error: "SCShareableContent probe cancelled")
        ) { complete in
            SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { content, error in
                if let error {
                    complete(ProbeOutcome(capturable: false, error: "\(error.localizedDescription)"))
                } else if let content {
                    complete(ProbeOutcome(
                        capturable: !content.displays.isEmpty,
                        error: content.displays.isEmpty ? "no shareable displays returned" : nil
                    ))
                } else {
                    complete(ProbeOutcome(capturable: false, error: "SCShareableContent probe did not complete"))
                }
            }
        }
        return (outcome.capturable, outcome.error)
    }
}
