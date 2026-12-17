import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

public enum WindowControl {
    public static let minCoordinate: Double = -100_000
    public static let maxCoordinate: Double = 100_000
    public static let minDimension: Double = 1
    public static let maxDimension: Double = 100_000

    /// Rejects non-finite or wildly out-of-range coordinates/sizes before any AX window write or serialization.
    public static func validateTargetFrame(_ frame: CGRect) throws {
        let x = Double(frame.origin.x)
        let y = Double(frame.origin.y)
        let w = Double(frame.size.width)
        let h = Double(frame.size.height)
        guard x.isFinite, y.isFinite, w.isFinite, h.isFinite else {
            throw ToolError.invalid("window frame coordinates and dimensions must be finite numbers")
        }
        guard x >= minCoordinate, x <= maxCoordinate, y >= minCoordinate, y <= maxCoordinate else {
            throw ToolError.invalid("window frame x/y must be within [\(Int(minCoordinate)), \(Int(maxCoordinate))]")
        }
        guard w >= minDimension, h >= minDimension else {
            throw ToolError.invalid("width and height must be at least 1")
        }
        guard w <= maxDimension, h <= maxDimension else {
            throw ToolError.invalid("window frame width/height must not exceed \(Int(maxDimension))")
        }
    }

    static func isScreenLocked() -> Bool {
        guard let dict = CGSessionCopyCurrentDictionary() as? [String: Any] else { return false }
        if let locked = dict["CGSSessionScreenIsLocked"] as? Bool { return locked }
        if let num = dict["CGSSessionScreenIsLocked"] as? NSNumber { return num.boolValue }
        return false
    }

    struct AXWindowCandidate {
        let index: Int
        let windowId: CGWindowID
        let frame: CGRect?
        let title: String
    }

    struct WindowTargetDescriptor {
        let windowId: CGWindowID
        let bounds: CGRect
        let title: String
        let layer: Int
    }

    /// Strict AX window resolution for write operations:
    /// 1. Exact non-zero CGWindowID match always wins.
    /// 2. Any candidate with a known non-zero mismatched CGWindowID is excluded.
    /// 3. An unknown-ID (`0`) candidate is only accepted when it is the unique frame-matching candidate,
    ///    no sibling CG window shares that frame, and additional attribution evidence confirms identity
    ///    (either a unique non-empty title match or sole window of the process on this layer).
    static func resolveWindowCandidateIndex(
        target: WindowTargetDescriptor,
        candidates: [AXWindowCandidate],
        siblingWindows: [WindowTargetDescriptor],
        tolerance: CGFloat = 2.0
    ) -> Int? {
        if target.windowId != 0, let exact = candidates.first(where: { $0.windowId == target.windowId }) {
            return exact.index
        }

        let unknownIdCandidates = candidates.filter { $0.windowId == 0 }
        let frameMatched = unknownIdCandidates.filter { candidate in
            guard let frame = candidate.frame else { return false }
            return frameMatches(frame, target.bounds, tolerance: tolerance)
        }
        guard frameMatched.count == 1, let only = frameMatched.first else {
            return nil
        }

        let sameLayerSiblings = siblingWindows.filter { $0.windowId != target.windowId && $0.layer == target.layer }
        if sameLayerSiblings.contains(where: { frameMatches($0.bounds, target.bounds, tolerance: tolerance) }) {
            return nil
        }

        let hasUniqueTitleMatch: Bool = {
            guard !target.title.isEmpty, only.title == target.title else { return false }
            let otherCandidateSharesTitle = candidates.contains { $0.index != only.index && $0.title == target.title }
            let siblingSharesTitle = sameLayerSiblings.contains { $0.title == target.title }
            return !otherCandidateSharesTitle && !siblingSharesTitle
        }()
        let isSoleWindow = (candidates.count == 1 && sameLayerSiblings.isEmpty)

        return (hasUniqueTitleMatch || isSoleWindow) ? only.index : nil
    }

    private static func resolveAXWindow(pid: pid_t, target: WindowInfo) -> AXNode? {
        let axApp = AXNode.application(pid: pid)
        let axWindows = axApp.allWindows
        if target.windowId != 0, let exact = axWindows.first(where: { $0.windowID == target.windowId }) {
            return exact
        }
        let candidates = axWindows.enumerated().map { idx, node in
            AXWindowCandidate(index: idx, windowId: node.windowID, frame: node.frame, title: node.title)
        }
        let siblings = WindowList.list(onScreenOnly: false, pid: pid)
            .filter { $0.windowId != target.windowId }
            .map { WindowTargetDescriptor(windowId: $0.windowId, bounds: $0.bounds, title: $0.title, layer: $0.layer) }
        let targetDesc = WindowTargetDescriptor(
            windowId: target.windowId,
            bounds: target.bounds,
            title: target.title,
            layer: target.layer
        )
        guard let idx = resolveWindowCandidateIndex(target: targetDesc, candidates: candidates, siblingWindows: siblings) else {
            return nil
        }
        return axWindows[idx]
    }

    public static func bringToFront(pid: pid_t, windowId: CGWindowID?) async throws -> ToolResult {
        let ticket = try ExecutionContext.activeWriteTicket()
        try ExecutionContext.checkWriteTicket(ticket, afterSideEffect: false)
        try Apps.assertNotSelf(pid)
        let app = try Apps.requireRunning(pid: pid)
        if isScreenLocked() {
            throw ToolError("screen_locked", "screen is locked; unlock the Mac before bringing apps to front")
        }

        var targetWindowInfo: WindowInfo? = nil
        var targetAXWindow: AXNode? = nil
        if let wid = windowId {
            let info = try WindowList.require(pid: pid, windowId: wid)
            targetWindowInfo = info
            if AXPermission.trusted {
                targetAXWindow = resolveAXWindow(pid: pid, target: info)
            }
        }

        let axApp = AXNode.application(pid: pid)
        let appName = app.localizedName ?? ""

        return try await runBringToFront(
            pid: pid,
            appName: appName,
            windowId: windowId,
            axTrusted: AXPermission.trusted,
            unhideIfHidden: { check in
                try await MainActor.run {
                    guard app.isHidden else { return false }
                    try check()
                    app.unhide()
                    return true
                }
            },
            unminimizeAndRaiseInitial: { check in
                var mutated = false
                if let axWin = targetAXWindow {
                    if axWin.minimized {
                        try check(mutated)
                        mutated = true
                        axWin.set(kAXMinimizedAttribute, kCFBooleanFalse)
                    }
                    try check(mutated)
                    mutated = true
                    axWin.perform(kAXRaiseAction)
                    try check(mutated)
                    axWin.set(kAXMainAttribute, kCFBooleanTrue)
                } else if windowId == nil, AXPermission.trusted {
                    let wins = axApp.allWindows
                    if !wins.isEmpty, wins.allSatisfy(\.minimized), let first = wins.first {
                        try check(mutated)
                        mutated = true
                        first.set(kAXMinimizedAttribute, kCFBooleanFalse)
                        try check(mutated)
                        first.perform(kAXRaiseAction)
                    }
                }
                return mutated
            },
            activateApp: { check in
                try await MainActor.run {
                    try check()
                    _ = app.activate()
                }
            },
            setAXFrontmost: { check in
                guard AXPermission.trusted else { return }
                try check()
                axApp.set(kAXFrontmostAttribute, kCFBooleanTrue)
            },
            isFrontmost: {
                await MainActor.run { Apps.frontmost?.processIdentifier == pid }
            },
            raiseAndVerifyWindow: { wid, isFront, check in
                let win: AXNode?
                if let existing = targetAXWindow {
                    win = existing
                } else if AXPermission.trusted {
                    let latestInfo = WindowList.find(windowId: wid).flatMap { $0.pid == pid ? $0 : nil } ?? targetWindowInfo
                    win = latestInfo.flatMap { resolveAXWindow(pid: pid, target: $0) }
                } else {
                    win = nil
                }
                if let win {
                    targetAXWindow = win
                    if win.minimized {
                        try check()
                        win.set(kAXMinimizedAttribute, kCFBooleanFalse)
                    }
                    try check()
                    win.perform(kAXRaiseAction)
                    try check()
                    win.set(kAXMainAttribute, kCFBooleanTrue)
                }
                guard isFront else { return false }
                return isWindowFrontForApp(pid: pid, windowId: wid, axApp: axApp, axWin: targetAXWindow)
            },
            timeoutSec: 1.0,
            pollIntervalNs: 50_000_000,
            sleep: { try await Task.sleep(nanoseconds: $0) },
            checkTicket: { afterSideEffect, message in
                try ExecutionContext.checkWriteTicket(
                    ticket,
                    afterSideEffect: afterSideEffect,
                    message: message
                )
            }
        )
    }

    static func runBringToFront(
        pid: pid_t,
        appName: String,
        windowId: CGWindowID?,
        axTrusted: Bool,
        unhideIfHidden: (@escaping () throws -> Void) async throws -> Bool,
        unminimizeAndRaiseInitial: ((Bool) throws -> Void) throws -> Bool,
        activateApp: (@escaping () throws -> Void) async throws -> Void,
        setAXFrontmost: (() throws -> Void) throws -> Void,
        isFrontmost: () async -> Bool,
        raiseAndVerifyWindow: (CGWindowID, Bool, () throws -> Void) throws -> Bool,
        timeoutSec: TimeInterval = 1.0,
        pollIntervalNs: UInt64 = 50_000_000,
        sleep: (UInt64) async throws -> Void = { try await Task.sleep(nanoseconds: $0) },
        checkTicket: @escaping (Bool, String?) throws -> Void
    ) async throws -> ToolResult {
        var didMutate = false
        try checkTicket(false, nil)

        // Unhide app if hidden.
        let unhid = try await unhideIfHidden {
            try checkTicket(false, nil)
        }
        if unhid { didMutate = true }

        // Unminimize and raise target window before activation.
        let raisedInitially = try unminimizeAndRaiseInitial { localMutated in
            try checkTicket(didMutate || localMutated, nil)
        }
        if raisedInitially { didMutate = true }

        // Activate using non-deprecated AppKit API plus AXFrontmost (reliable across apps when trusted).
        let mutatedBeforeActivate = didMutate
        try await activateApp {
            try checkTicket(mutatedBeforeActivate, nil)
        }
        didMutate = true

        try setAXFrontmost {
            try checkTicket(true, "request cancelled while bringing pid \(pid) to front")
        }

        // Wait up to `timeoutSec` for frontmost confirmation.
        let deadline = Date().addingTimeInterval(timeoutSec)
        var isFront = false
        var windowConfirmed = (windowId == nil)

        while Date() < deadline {
            try checkTicket(true, "request cancelled while bringing pid \(pid) to front")
            isFront = await isFrontmost()
            if let wid = windowId {
                windowConfirmed = try raiseAndVerifyWindow(wid, isFront) {
                    try checkTicket(true, "request cancelled while bringing pid \(pid) to front")
                }
            }
            if isFront && windowConfirmed { break }
            if !isFront {
                try await activateApp {
                    try checkTicket(true, "request cancelled while bringing pid \(pid) to front")
                }
                try setAXFrontmost {
                    try checkTicket(true, "request cancelled while bringing pid \(pid) to front")
                }
            }
            do {
                try await sleep(pollIntervalNs)
            } catch {
                throw ToolError("user_aborted", "request cancelled while bringing pid \(pid) to front", completion: 2)
            }
        }

        try checkTicket(true, "request cancelled while bringing pid \(pid) to front")

        guard isFront else {
            if !axTrusted {
                throw ToolError("permission_denied", "Accessibility permission is required to bring pid \(pid) to front")
            }
            throw ToolError("timeout", "app pid \(pid) did not become frontmost within \(Int(timeoutSec * 1000))ms")
        }

        if let wid = windowId, !windowConfirmed {
            if !axTrusted {
                throw ToolError("permission_denied", "Accessibility permission is required to raise and verify window \(wid)")
            }
            throw ToolError("timeout", "window \(wid) of pid \(pid) could not be confirmed as front/focused window")
        }

        var structured: [String: JSONValue] = [
            "pid": .int(Int(pid)),
            "app_name": .string(appName),
            "frontmost": .bool(true),
            "via": .string("ax-focus"),
            "effect": .string("confirmed"),
        ]
        if let wid = windowId {
            structured["window_id"] = .int(Int(wid))
        }
        let winPart = windowId.map { " window_id=\($0)" } ?? ""
        return .ok("brought pid=\(pid) (\(appName)) to front\(winPart)", structured: .object(structured))
    }

    private static func isWindowFrontForApp(pid: pid_t, windowId: CGWindowID, axApp: AXNode, axWin: AXNode?) -> Bool {
        if let axWin, axWin.minimized { return false }
        if AXPermission.trusted {
            if let focused = copyAXWindow(axApp, kAXFocusedWindowAttribute), focused.windowID == windowId {
                return true
            }
            if let main = copyAXWindow(axApp, kAXMainWindowAttribute), main.windowID == windowId {
                return true
            }
        }
        // Fallback check via WindowServer order for this process.
        if let top = WindowList.list(onScreenOnly: true, pid: pid).first(where: { $0.layer == 0 }), top.windowId == windowId {
            return true
        }
        return false
    }

    private static func copyAXWindow(_ axApp: AXNode, _ attr: String) -> AXNode? {
        guard let v = axApp.attr(attr), CFGetTypeID(v) == AXUIElementGetTypeID() else { return nil }
        return AXNode(v as! AXUIElement)
    }

    public static func setWindowFrame(pid: pid_t, windowId: CGWindowID, targetFrame: CGRect) async throws -> ToolResult {
        let ticket = try ExecutionContext.activeWriteTicket()
        try ExecutionContext.checkWriteTicket(ticket, afterSideEffect: false)
        try validateTargetFrame(targetFrame)
        try Apps.assertNotSelf(pid)
        _ = try Apps.requireRunning(pid: pid)
        let targetInfo = try WindowList.require(pid: pid, windowId: windowId)

        guard AXPermission.trusted else {
            throw ToolError("permission_denied", "Accessibility permission is required for set_window_frame")
        }
        guard let axWin = resolveAXWindow(pid: pid, target: targetInfo) else {
            if isScreenLocked() {
                throw ToolError("screen_locked", "screen is locked; Accessibility cannot reach window \(windowId)")
            }
            throw ToolError("window_id_not_found", "could not unambiguously resolve AX window \(windowId) for pid \(pid)")
        }
        if axWin.bool("AXFullScreen") == true {
            throw ToolError("invalid_arguments", "cannot set frame of a full-screen window; exit full-screen first")
        }
        if axWin.minimized {
            throw ToolError("window_not_visible", "window \(windowId) is minimized; bring_to_front before setting its frame")
        }

        return try await applyAndVerifyWindowFrame(
            pid: pid,
            windowId: windowId,
            targetFrame: targetFrame,
            setPosition: { axWin.setPosition($0) },
            setSize: { axWin.setSize($0) },
            readFrame: { readFrame(axWin: axWin, windowId: windowId, pid: pid) },
            checkTicket: { afterSideEffect, message, structured in
                try ExecutionContext.checkWriteTicket(
                    ticket,
                    afterSideEffect: afterSideEffect,
                    message: message,
                    structured: structured
                )
            }
        )
    }

    static func applyAndVerifyWindowFrame(
        pid: pid_t,
        windowId: CGWindowID,
        targetFrame: CGRect,
        tolerance: CGFloat = 2.0,
        retryDelayNs: UInt64 = 40_000_000,
        pollTimeout: TimeInterval = 0.35,
        pollIntervalNs: UInt64 = 40_000_000,
        setPosition: (CGPoint) -> Bool,
        setSize: (CGSize) -> Bool,
        readFrame: () -> CGRect?,
        checkTicket: ((Bool, String?, JSONValue?) throws -> Void)? = nil
    ) async throws -> ToolResult {
        try validateTargetFrame(targetFrame)

        let abortStructured: JSONValue = [
            "pid": .int(Int(pid)),
            "window_id": .int(Int(windowId)),
            "requested": .rect(targetFrame),
            "via": .string("ax-value"),
            "effect": .string("unverifiable"),
        ]
        let guardCheck: (Bool, String?) throws -> Void = { afterSideEffect, message in
            if let checkTicket {
                try checkTicket(afterSideEffect, message, afterSideEffect ? abortStructured : nil)
            } else if let ticket = ExecutionContext.writeTicket {
                try ExecutionContext.checkWriteTicket(
                    ticket,
                    afterSideEffect: afterSideEffect,
                    message: message,
                    structured: afterSideEffect ? abortStructured : nil
                )
            } else if Task.isCancelled {
                throw ToolError(
                    "user_aborted",
                    message ?? "request cancelled",
                    structured: afterSideEffect ? abortStructured : nil,
                    completion: afterSideEffect ? 2 : 1
                )
            }
        }

        try guardCheck(false, "request cancelled before setting window frame")

        // First set position, then size; if clamping happened (e.g. shrinking from a larger window), set position once more.
        let posOk = setPosition(targetFrame.origin)
        try guardCheck(posOk, posOk ? "request cancelled while setting window \(windowId) frame" : "request cancelled before setting window frame")
        let sizeOk = setSize(targetFrame.size)
        if !posOk && !sizeOk {
            throw ToolError("internal_error", "AX rejected both position and size changes for window \(windowId)", completion: 1)
        }
        try guardCheck(true, "request cancelled while verifying window \(windowId) frame")

        var actual: CGRect? = readFrame()
        let needsRetry = actual.map { !frameMatches($0, targetFrame, tolerance: tolerance) } ?? true
        if needsRetry {
            if retryDelayNs > 0 {
                do {
                    try await Task.sleep(nanoseconds: retryDelayNs)
                } catch {
                    throw ToolError(
                        "user_aborted",
                        "request cancelled while verifying window \(windowId) frame",
                        structured: abortStructured,
                        completion: 2
                    )
                }
            }
            try guardCheck(true, "request cancelled while verifying window \(windowId) frame")

            _ = setPosition(targetFrame.origin)
            try guardCheck(true, "request cancelled while verifying window \(windowId) frame")
            _ = setSize(targetFrame.size)
            try guardCheck(true, "request cancelled while verifying window \(windowId) frame")
            if let f = readFrame() {
                actual = f
            }

            let deadline = Date().addingTimeInterval(pollTimeout)
            while !(actual.map { frameMatches($0, targetFrame, tolerance: tolerance) } ?? false) && Date() < deadline {
                try guardCheck(true, "request cancelled while verifying window \(windowId) frame")
                if pollIntervalNs > 0 {
                    do {
                        try await Task.sleep(nanoseconds: pollIntervalNs)
                    } catch {
                        throw ToolError(
                            "user_aborted",
                            "request cancelled while verifying window \(windowId) frame",
                            structured: abortStructured,
                            completion: 2
                        )
                    }
                }
                try guardCheck(true, "request cancelled while verifying window \(windowId) frame")
                if let f = readFrame() {
                    actual = f
                    if frameMatches(f, targetFrame, tolerance: tolerance) { break }
                }
            }
        }

        try guardCheck(true, "request cancelled while verifying window \(windowId) frame")

        guard let settled = actual else {
            return .error(
                "unverifiable",
                "window \(windowId) frame write was accepted but actual frame could not be read back",
                structured: [
                    "pid": .int(Int(pid)),
                    "window_id": .int(Int(windowId)),
                    "requested": .rect(targetFrame),
                    "via": .string("ax-value"),
                    "effect": .string("unverifiable"),
                ],
                completion: 2
            )
        }

        guard frameMatches(settled, targetFrame, tolerance: tolerance) else {
            let msg = String(
                format: "window %u frame settled at (%.1f,%.1f %.1fx%.1f) instead of requested (%.1f,%.1f %.1fx%.1f)",
                windowId, settled.minX, settled.minY, settled.width, settled.height,
                targetFrame.minX, targetFrame.minY, targetFrame.width, targetFrame.height
            )
            return .error(
                "internal_error",
                msg,
                structured: [
                    "pid": .int(Int(pid)),
                    "window_id": .int(Int(windowId)),
                    "requested": .rect(targetFrame),
                    "actual": .rect(settled),
                    "reason": .string("frame_mismatch"),
                    "via": .string("ax-value"),
                ],
                completion: 2
            )
        }

        let structured: JSONValue = [
            "pid": .int(Int(pid)),
            "window_id": .int(Int(windowId)),
            "frame": .rect(settled),
            "via": .string("ax-value"),
            "effect": .string("confirmed"),
        ]
        let text = String(
            format: "set window %u frame to %.0f,%.0f %.0fx%.0f",
            windowId, settled.minX, settled.minY, settled.width, settled.height
        )
        return .ok(text, structured: structured)
    }

    private static func readFrame(axWin: AXNode, windowId: CGWindowID, pid: pid_t) -> CGRect? {
        if let frame = axWin.frame { return frame }
        if let info = WindowList.find(windowId: windowId), info.pid == pid {
            return info.bounds
        }
        return nil
    }

    static func frameMatches(_ actual: CGRect, _ target: CGRect, tolerance: CGFloat) -> Bool {
        abs(actual.minX - target.minX) <= tolerance
            && abs(actual.minY - target.minY) <= tolerance
            && abs(actual.width - target.width) <= tolerance
            && abs(actual.height - target.height) <= tolerance
    }
}
