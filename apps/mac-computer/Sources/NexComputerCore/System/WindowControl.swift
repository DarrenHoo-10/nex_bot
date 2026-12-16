import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

public enum WindowControl {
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
        if Task.isCancelled {
            throw ToolError("user_aborted", "request cancelled", completion: 1)
        }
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

        // Unhide app if hidden.
        await MainActor.run {
            if app.isHidden { app.unhide() }
        }

        // Unminimize and raise target window before activation.
        if let axWin = targetAXWindow {
            if axWin.minimized {
                axWin.set(kAXMinimizedAttribute, kCFBooleanFalse)
            }
            axWin.perform(kAXRaiseAction)
            axWin.set(kAXMainAttribute, kCFBooleanTrue)
        } else if windowId == nil, AXPermission.trusted {
            // If all windows are minimized and none specifically requested, unminimize the first one.
            let wins = axApp.allWindows
            if !wins.isEmpty, wins.allSatisfy(\.minimized), let first = wins.first {
                first.set(kAXMinimizedAttribute, kCFBooleanFalse)
                first.perform(kAXRaiseAction)
            }
        }

        // Activate using non-deprecated AppKit API plus AXFrontmost (reliable across apps when trusted).
        await MainActor.run {
            _ = app.activate()
        }
        if AXPermission.trusted {
            axApp.set(kAXFrontmostAttribute, kCFBooleanTrue)
        }

        // Wait up to 1.0s for frontmost confirmation.
        let deadline = Date().addingTimeInterval(1.0)
        var isFront = false
        var windowConfirmed = (windowId == nil)

        while Date() < deadline {
            if Task.isCancelled {
                throw ToolError("user_aborted", "request cancelled while bringing pid \(pid) to front", completion: 2)
            }
            isFront = await MainActor.run { Apps.frontmost?.processIdentifier == pid }
            if let wid = windowId {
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
                        win.set(kAXMinimizedAttribute, kCFBooleanFalse)
                    }
                    win.perform(kAXRaiseAction)
                    win.set(kAXMainAttribute, kCFBooleanTrue)
                }
                if isFront {
                    windowConfirmed = isWindowFrontForApp(pid: pid, windowId: wid, axApp: axApp, axWin: targetAXWindow)
                }
            }
            if isFront && windowConfirmed { break }
            if !isFront {
                await MainActor.run { _ = app.activate() }
                if AXPermission.trusted { axApp.set(kAXFrontmostAttribute, kCFBooleanTrue) }
            }
            do {
                try await Task.sleep(nanoseconds: 50_000_000)
            } catch {
                throw ToolError("user_aborted", "request cancelled while bringing pid \(pid) to front", completion: 2)
            }
        }

        guard isFront else {
            if !AXPermission.trusted {
                throw ToolError("permission_denied", "Accessibility permission is required to bring pid \(pid) to front")
            }
            throw ToolError("timeout", "app pid \(pid) did not become frontmost within 1000ms")
        }

        if let wid = windowId, !windowConfirmed {
            if !AXPermission.trusted {
                throw ToolError("permission_denied", "Accessibility permission is required to raise and verify window \(wid)")
            }
            throw ToolError("timeout", "window \(wid) of pid \(pid) could not be confirmed as front/focused window")
        }

        var structured: [String: JSONValue] = [
            "pid": .int(Int(pid)),
            "app_name": .string(app.localizedName ?? ""),
            "frontmost": .bool(true),
            "via": .string("ax-focus"),
            "effect": .string("confirmed"),
        ]
        if let wid = windowId {
            structured["window_id"] = .int(Int(wid))
        }
        let winPart = windowId.map { " window_id=\($0)" } ?? ""
        return .ok("brought pid=\(pid) (\(app.localizedName ?? "")) to front\(winPart)", structured: .object(structured))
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
        if Task.isCancelled {
            throw ToolError("user_aborted", "request cancelled", completion: 1)
        }
        try Apps.assertNotSelf(pid)
        _ = try Apps.requireRunning(pid: pid)
        let targetInfo = try WindowList.require(pid: pid, windowId: windowId)

        guard targetFrame.width >= 1 && targetFrame.height >= 1 else {
            throw ToolError.invalid("width and height must be at least 1")
        }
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
            readFrame: { readFrame(axWin: axWin, windowId: windowId, pid: pid) }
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
        readFrame: () -> CGRect?
    ) async throws -> ToolResult {
        if Task.isCancelled {
            throw ToolError("user_aborted", "request cancelled before setting window frame", completion: 1)
        }

        // First set position, then size; if clamping happened (e.g. shrinking from a larger window), set position once more.
        let posOk = setPosition(targetFrame.origin)
        let sizeOk = setSize(targetFrame.size)
        if !posOk && !sizeOk {
            throw ToolError("internal_error", "AX rejected both position and size changes for window \(windowId)", completion: 1)
        }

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
            } else if Task.isCancelled {
                throw ToolError(
                    "user_aborted",
                    "request cancelled while verifying window \(windowId) frame",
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

            _ = setPosition(targetFrame.origin)
            _ = setSize(targetFrame.size)
            if let f = readFrame() {
                actual = f
            }

            let deadline = Date().addingTimeInterval(pollTimeout)
            while !(actual.map { frameMatches($0, targetFrame, tolerance: tolerance) } ?? false) && Date() < deadline {
                if pollIntervalNs > 0 {
                    do {
                        try await Task.sleep(nanoseconds: pollIntervalNs)
                    } catch {
                        throw ToolError(
                            "user_aborted",
                            "request cancelled while verifying window \(windowId) frame",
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
                } else if Task.isCancelled {
                    throw ToolError(
                        "user_aborted",
                        "request cancelled while verifying window \(windowId) frame",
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
                if let f = readFrame() {
                    actual = f
                    if frameMatches(f, targetFrame, tolerance: tolerance) { break }
                }
            }
        }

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
