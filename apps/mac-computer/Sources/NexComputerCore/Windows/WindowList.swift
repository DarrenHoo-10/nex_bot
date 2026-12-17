import AppKit
import CoreGraphics
import Darwin

/// One top-level window as WindowServer reports it. `bounds` are Quartz global points.
public struct WindowInfo {
    public var pid: pid_t
    public var windowId: CGWindowID
    public var appName: String
    public var title: String
    public var bounds: CGRect
    public var layer: Int
    public var isOnScreen: Bool
    /// Higher = closer to the front (0 is the back-most listed window).
    public var zIndex: Int
    public var alpha: Double

    public var json: JSONValue {
        [
            "pid": .int(Int(pid)), "window_id": .int(Int(windowId)), "app_name": .string(appName),
            "title": .string(title), "bounds": .rect(bounds), "layer": .int(layer),
            "is_on_screen": .bool(isOnScreen), "z_index": .int(zIndex),
        ]
    }
}

public enum WindowList {
    /// Windows front to back. Without `pid`: layer-0 windows only. With `pid`: every layer of that process.
    /// `onScreenOnly: false` also includes minimized / hidden / other-Space windows.
    public static func list(onScreenOnly: Bool, pid: pid_t? = nil) -> [WindowInfo] {
        let opts: CGWindowListOption = onScreenOnly ? [.optionOnScreenOnly, .excludeDesktopElements] : [.optionAll, .excludeDesktopElements]
        guard let info = CGWindowListCopyWindowInfo(opts, kCGNullWindowID) as? [[String: Any]] else { return [] }
        var out: [WindowInfo] = []
        let count = info.count
        for (i, w) in info.enumerated() {
            guard let owner = (w[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value,
                  let id = (w[kCGWindowNumber as String] as? NSNumber)?.uint32Value,
                  let b = w[kCGWindowBounds as String] as? [String: Any] else { continue }
            let layer = (w[kCGWindowLayer as String] as? NSNumber)?.intValue ?? 0
            if let pid { if owner != pid { continue } } else if layer != 0 { continue }
            let rect = CGRect(dictionaryRepresentation: b as CFDictionary) ?? .zero
            if rect.width < 1 || rect.height < 1 { continue }
            out.append(WindowInfo(
                pid: owner, windowId: id,
                appName: w[kCGWindowOwnerName as String] as? String ?? "",
                title: w[kCGWindowName as String] as? String ?? "",
                bounds: rect, layer: layer,
                isOnScreen: (w[kCGWindowIsOnscreen as String] as? NSNumber)?.boolValue ?? false,
                zIndex: count - i,
                alpha: (w[kCGWindowAlpha as String] as? NSNumber)?.doubleValue ?? 1))
        }
        return out
    }

    /// Any window by id, including off-screen ones.
    public static func find(windowId: CGWindowID) -> WindowInfo? {
        guard let info = CGWindowListCopyWindowInfo([.optionIncludingWindow], windowId) as? [[String: Any]],
              let w = info.first,
              let owner = (w[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value,
              let b = w[kCGWindowBounds as String] as? [String: Any] else { return nil }
        return WindowInfo(
            pid: owner, windowId: windowId,
            appName: w[kCGWindowOwnerName as String] as? String ?? "",
            title: w[kCGWindowName as String] as? String ?? "",
            bounds: CGRect(dictionaryRepresentation: b as CFDictionary) ?? .zero,
            layer: (w[kCGWindowLayer as String] as? NSNumber)?.intValue ?? 0,
            isOnScreen: (w[kCGWindowIsOnscreen as String] as? NSNumber)?.boolValue ?? false,
            zIndex: 0, alpha: (w[kCGWindowAlpha as String] as? NSNumber)?.doubleValue ?? 1)
    }

    /// The window, checked against the claimed owner. Throws `window_id_not_found` /
    /// `window_owner_pid_mismatch`.
    public static func require(pid: pid_t, windowId: CGWindowID) throws -> WindowInfo {
        guard let w = find(windowId: windowId) else {
            throw ToolError("window_id_not_found", "window \(windowId) does not exist; call list_windows again")
        }
        guard w.pid == pid else {
            throw ToolError("window_owner_pid_mismatch", "window \(windowId) belongs to pid \(w.pid), not \(pid)",
                            structured: ["owner_pid": .int(Int(w.pid))])
        }
        return w
    }

    /// The AXWindow behind a CGWindowID: exact id match first, then the window whose frame matches.
    public static func axWindow(pid: pid_t, windowId: CGWindowID) -> AXNode? {
        let app = AXNode.application(pid: pid)
        let candidates = app.allWindows
        if let exact = candidates.first(where: { $0.windowID == windowId }) { return exact }
        guard let info = find(windowId: windowId) else { return nil }
        // Frame fallback only among windows whose id is unknown, and only when exactly one matches:
        // never hand back a window that is known to be a different one.
        let matches = candidates.filter { w in
            guard w.windowID == 0, let f = w.frame else { return false }
            return abs(f.minX - info.bounds.minX) < 2 && abs(f.minY - info.bounds.minY) < 2
                && abs(f.width - info.bounds.width) < 2 && abs(f.height - info.bounds.height) < 2
        }
        return matches.count == 1 ? matches[0] : nil
    }

    /// The window under a global point (front-most layer-0 window), skipping the given pids.
    public static func windowAt(_ p: CGPoint, excluding: Set<pid_t> = []) -> WindowInfo? {
        list(onScreenOnly: true).first { !excluding.contains($0.pid) && $0.bounds.contains(p) && $0.alpha > 0 }
    }

    /// The front-most visible on-screen window at a global point across normal and floating layers (`layer >= 0`).
    public static func topmostWindowAt(_ p: CGPoint, excluding: Set<pid_t> = []) -> WindowInfo? {
        let opts: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
        guard let info = CGWindowListCopyWindowInfo(opts, kCGNullWindowID) as? [[String: Any]] else { return nil }
        let count = info.count
        for (i, w) in info.enumerated() {
            guard let owner = (w[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value,
                  let id = (w[kCGWindowNumber as String] as? NSNumber)?.uint32Value,
                  let b = w[kCGWindowBounds as String] as? [String: Any] else { continue }
            if excluding.contains(owner) { continue }
            let layer = (w[kCGWindowLayer as String] as? NSNumber)?.intValue ?? 0
            guard layer >= 0 else { continue }
            let alpha = (w[kCGWindowAlpha as String] as? NSNumber)?.doubleValue ?? 1
            guard alpha > 0 else { continue }
            let rect = CGRect(dictionaryRepresentation: b as CFDictionary) ?? .zero
            guard rect.width >= 1, rect.height >= 1, rect.contains(p) else { continue }
            return WindowInfo(
                pid: owner, windowId: id,
                appName: w[kCGWindowOwnerName as String] as? String ?? "",
                title: w[kCGWindowName as String] as? String ?? "",
                bounds: rect, layer: layer,
                isOnScreen: (w[kCGWindowIsOnscreen as String] as? NSNumber)?.boolValue ?? false,
                zIndex: count - i,
                alpha: alpha
            )
        }
        return nil
    }
}

public enum Apps {
    public static let protectedBundleIDPrefix = "cn.nexorai.nexbot"

    public static func running(pid: pid_t) -> NSRunningApplication? { NSRunningApplication(processIdentifier: pid) }

    public static func requireRunning(pid: pid_t) throws -> NSRunningApplication {
        guard let app = running(pid: pid), !app.isTerminated else {
            throw ToolError("pid_not_running", "no running app with pid \(pid); call list_apps again")
        }
        return app
    }

    public static var frontmost: NSRunningApplication? { NSWorkspace.shared.frontmostApplication }

    /// Parent PID of `pid` via sysctl (`KERN_PROC_PID`), or nil if unavailable.
    static func parentPID(of pid: pid_t) -> pid_t? {
        guard pid > 1 else { return nil }
        var mib: [Int32] = [CTL_KERN, KERN_PROC, KERN_PROC_PID, pid]
        var info = kinfo_proc()
        var size = MemoryLayout<kinfo_proc>.size
        let rc = sysctl(&mib, u_int(mib.count), &info, &size, nil, 0)
        guard rc == 0, size >= MemoryLayout<kinfo_proc>.size else { return nil }
        let ppid = info.kp_eproc.e_ppid
        return ppid > 0 ? ppid : nil
    }

    /// The test fixture app shares the prefix but must stay drivable.
    public static let fixtureBundleID = "cn.nexorai.nexbot.computer.fixture"

    static func isProtectedBundleID(_ bundleId: String?) -> Bool {
        guard let id = bundleId?.lowercased() else { return false }
        return id.hasPrefix(protectedBundleIDPrefix) && id != fixtureBundleID
    }

    /// Computes the set of protected PIDs: `selfPID`, its ancestor chain up to (excluding) launchd (pid 1),
    /// and any running app whose bundle identifier starts with `cn.nexorai.nexbot`.
    static func protectedPIDs(
        selfPID: pid_t,
        parentOf: (pid_t) -> pid_t?,
        runningApps: [(pid: pid_t, bundleId: String?)]
    ) -> Set<pid_t> {
        var pids = Set<pid_t>()
        if selfPID > 1 {
            pids.insert(selfPID)
            var current = selfPID
            for _ in 0..<64 {
                guard let parent = parentOf(current), parent > 1, parent != current, !pids.contains(parent) else { break }
                pids.insert(parent)
                current = parent
            }
        }
        for app in runningApps where app.pid > 1 {
            if isProtectedBundleID(app.bundleId) {
                pids.insert(app.pid)
            }
        }
        return pids
    }

    public static func protectedPIDs() -> Set<pid_t> {
        let runningApps = NSWorkspace.shared.runningApplications.compactMap { app -> (pid: pid_t, bundleId: String?)? in
            guard !app.isTerminated, app.processIdentifier > 1 else { return nil }
            return (pid: app.processIdentifier, bundleId: app.bundleIdentifier)
        }
        return protectedPIDs(
            selfPID: ProcessInfo.processInfo.processIdentifier,
            parentOf: parentPID(of:),
            runningApps: runningApps
        )
    }

    static func selfTargetError() -> ToolError {
        ToolError("self_target", "nex-computer does not operate NexBot or its own process")
    }

    /// NexBot, this driver, and its host ancestor chain never take input from us.
    public static func assertNotSelf(_ pid: pid_t) throws {
        guard pid > 1 else { return }
        if protectedPIDs().contains(pid) || isProtectedBundleID(running(pid: pid)?.bundleIdentifier) {
            throw selfTargetError()
        }
    }
}
