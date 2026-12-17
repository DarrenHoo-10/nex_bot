import AppKit

/// Where an action or read is aimed, after reading `pid` / `window_id` / `target` / `scope` / `element_token`.
public enum ResolvedTarget {
    case window(pid: pid_t, windowId: CGWindowID)
    case desktop(displayId: CGDirectDisplayID?)

    public var pid: pid_t? { if case .window(let p, _) = self { return p } else { return nil } }
    public var windowId: CGWindowID? { if case .window(_, let w) = self { return w } else { return nil } }
}

public enum TargetResolver {
    /// Accepts `pid` + `window_id`, `target:{kind:"window",pid,window_id}`, `target:{kind:"desktop",display_id}`,
    /// `scope:"desktop"`, or just an `element_token` (its snapshot names the window).
    /// - Parameter allowDesktop: false for window-only tools.
    public static func resolve(_ args: ToolArgs, allowDesktop: Bool) throws -> ResolvedTarget {
        let target = try args.object("target")
        let kind = try target?.string("kind")
        let scope = try args.string("scope")
        if let kind, kind != "window", kind != "desktop" {
            throw ToolError.invalid("target.kind must be window or desktop")
        }
        if let scope, scope != "window", scope != "desktop" {
            throw ToolError.invalid("scope must be window or desktop")
        }
        if let scope, let kind, scope != kind {
            throw ToolError.invalid("conflicting scope '\(scope)' and target.kind '\(kind)'")
        }
        if scope == "desktop" || kind == "desktop" {
            guard allowDesktop else {
                throw ToolError.invalid("this tool needs one window (pid + window_id), not the desktop")
            }
            return .desktop(displayId: try displayId(target))
        }
        let targetPid = try target?.int("pid")
        let topPid = try args.int("pid")
        if let targetPid, let topPid, targetPid != topPid {
            throw ToolError.invalid("conflicting pid between target.pid (\(targetPid)) and pid (\(topPid))")
        }
        let targetWindowId = try target?.int("window_id")
        let topWindowId = try args.int("window_id")
        if let targetWindowId, let topWindowId, targetWindowId != topWindowId {
            throw ToolError.invalid("conflicting window_id between target.window_id (\(targetWindowId)) and window_id (\(topWindowId))")
        }
        var pid = targetPid ?? topPid
        var windowId = targetWindowId ?? topWindowId
        if let token = try args.string("element_token"), let parsed = SnapshotStore.parseToken(token),
           let snap = SnapshotStore.shared.snapshot(id: parsed.snapshotId)
        {
            if pid == nil { pid = Int(snap.pid) }
            if windowId == nil { windowId = Int(snap.windowId) }
            if pid != Int(snap.pid) || windowId != Int(snap.windowId) {
                throw ToolError.invalid("element_token belongs to pid \(snap.pid) window \(snap.windowId), not the given target")
            }
        }
        guard let p = pid, p > 0, let w = windowId, w > 0 else {
            throw ToolError.invalid("pass pid and window_id from list_windows (or an element_token)")
        }
        guard let pid32 = pid_t(exactly: p), let wid = CGWindowID(exactly: w) else {
            throw ToolError.invalid("pid or window_id out of range")
        }
        try Apps.assertNotSelf(pid32)
        return .window(pid: pid32, windowId: wid)
    }

    static func displayId(_ target: ToolArgs?) throws -> CGDirectDisplayID? {
        guard let target, target.has("display_id") else { return nil }
        if let s = try? target.string("display_id") {
            if s == "primary" || s == "main" { return CGMainDisplayID() }
            if let n = UInt32(s) { return n }
            throw ToolError.invalid("display_id must be 'primary' or a display number")
        }
        guard let n = try target.int("display_id") else { return nil }
        guard let id = CGDirectDisplayID(exactly: n) else { throw ToolError.invalid("display_id out of range") }
        return id
    }
}
