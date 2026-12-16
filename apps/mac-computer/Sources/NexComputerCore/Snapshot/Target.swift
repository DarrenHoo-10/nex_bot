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
        if scope == "desktop" || kind == "desktop" {
            guard allowDesktop else {
                throw ToolError.invalid("this tool needs one window (pid + window_id), not the desktop")
            }
            return .desktop(displayId: try displayId(target))
        }
        if let kind, kind != "window" { throw ToolError.invalid("target.kind must be window or desktop") }
        var pid = try target?.int("pid") ?? args.int("pid")
        var windowId = try target?.int("window_id") ?? args.int("window_id")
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
