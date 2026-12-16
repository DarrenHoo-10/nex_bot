import AppKit
import ApplicationServices

/// Maps between a screenshot's pixel space and Quartz global points.
/// `frame` is the captured area in global points; `imageSize` is the returned image in pixels.
public struct PixelGeometry: Equatable {
    public var frame: CGRect
    public var imageSize: CGSize

    public init(frame: CGRect, imageSize: CGSize) {
        self.frame = frame
        self.imageSize = imageSize
    }

    public var scaleX: Double { imageSize.width > 0 ? Double(imageSize.width / max(frame.width, 1)) : 1 }
    public var scaleY: Double { imageSize.height > 0 ? Double(imageSize.height / max(frame.height, 1)) : 1 }

    public func toGlobal(_ x: Double, _ y: Double) -> CGPoint {
        CGPoint(x: Double(frame.minX) + x / scaleX, y: Double(frame.minY) + y / scaleY)
    }

    public func toPixel(_ p: CGPoint) -> CGPoint {
        CGPoint(x: (Double(p.x) - Double(frame.minX)) * scaleX, y: (Double(p.y) - Double(frame.minY)) * scaleY)
    }

    public func toPixel(_ r: CGRect) -> CGRect {
        let o = toPixel(r.origin)
        return CGRect(x: o.x, y: o.y, width: Double(r.width) * scaleX, height: Double(r.height) * scaleY)
    }

    public func containsPixel(_ x: Double, _ y: Double) -> Bool {
        x >= 0 && y >= 0 && x <= Double(imageSize.width) && y <= Double(imageSize.height)
    }
}

/// One element row of a window snapshot. Holds the live AXUIElement for actions.
public final class ElementRef {
    public let index: Int
    public let element: AXUIElement
    public let role: String
    public let subrole: String
    public let label: String
    public let identifier: String
    /// nil for secure fields and elements without a value.
    public let value: String?
    /// Global points, nil when the element reports no frame.
    public let frame: CGRect?
    public let enabled: Bool
    public let focused: Bool
    public let selected: Bool
    public let actions: [String]
    public let depth: Int
    public let parentIndex: Int?
    /// Stable identity across snapshots of the same window (role + label/identifier + sibling ordinal path),
    /// used by `since` diffs.
    public let signature: String

    public init(index: Int, element: AXUIElement, role: String, subrole: String, label: String, identifier: String,
                value: String?, frame: CGRect?, enabled: Bool, focused: Bool, selected: Bool, actions: [String],
                depth: Int, parentIndex: Int?, signature: String)
    {
        self.index = index
        self.element = element
        self.role = role
        self.subrole = subrole
        self.label = label
        self.identifier = identifier
        self.value = value
        self.frame = frame
        self.enabled = enabled
        self.focused = focused
        self.selected = selected
        self.actions = actions
        self.depth = depth
        self.parentIndex = parentIndex
        self.signature = signature
    }

    public var node: AXNode { AXNode(element) }
    public var isSecure: Bool { subrole == "AXSecureTextField" || role == "AXSecureTextField" }
}

/// The walk parameters a snapshot was taken with; `since` diffs only compare equal parameters.
public struct SnapshotParams: Equatable {
    public var query: String?
    public var maxElements: Int
    public var maxDepth: Int
    public init(query: String?, maxElements: Int, maxDepth: Int) {
        self.query = query
        self.maxElements = maxElements
        self.maxDepth = maxDepth
    }
}

public final class WindowSnapshot {
    public let id: String
    public let pid: pid_t
    public let windowId: CGWindowID
    public let createdAt: Date
    public let params: SnapshotParams
    public let elements: [ElementRef]
    public let appName: String
    public let windowTitle: String
    /// Window frame (global points) when the tree was read.
    public let windowFrame: CGRect

    public init(id: String, pid: pid_t, windowId: CGWindowID, params: SnapshotParams, elements: [ElementRef],
                appName: String, windowTitle: String, windowFrame: CGRect, createdAt: Date = Date())
    {
        self.id = id
        self.pid = pid
        self.windowId = windowId
        self.params = params
        self.elements = elements
        self.appName = appName
        self.windowTitle = windowTitle
        self.windowFrame = windowFrame
        self.createdAt = createdAt
    }

    public func element(_ index: Int) -> ElementRef? {
        guard index >= 0, index < elements.count, elements[index].index == index else {
            return elements.first { $0.index == index }
        }
        return elements[index]
    }

    public func token(_ index: Int) -> String { "\(id):\(index)" }
}

/// The last zoom image of a window: lets `from_zoom:true` coordinates map back to global points.
public struct ZoomGeometry {
    public var geometry: PixelGeometry
    /// The full window frame (global points) when the zoom was taken, so later input can follow a moved window.
    public var windowFrame: CGRect?
    public var createdAt: Date
    public init(geometry: PixelGeometry, windowFrame: CGRect? = nil, createdAt: Date = Date()) {
        self.geometry = geometry
        self.windowFrame = windowFrame
        self.createdAt = createdAt
    }
}

/// Process-wide store of window snapshots, element tokens and screenshot geometries. Thread-safe.
///
/// Token rules: `<snapshot_id>:<N>`, snapshot ids are `s` + 8 lowercase hex digits. A new tree snapshot of the
/// same (pid, window_id) makes the older snapshots of that window stale (tokens refused with `stale_snapshot`),
/// but they stay readable for `since` diffs until evicted (64 snapshots kept).
public final class SnapshotStore {
    public static let shared = SnapshotStore()

    private let lock = NSLock()
    private var counter: UInt32 = UInt32.random(in: 0x100 ... 0xFFFF) << 8
    private var byId: [String: WindowSnapshot] = [:]
    private var order: [String] = []
    private var latestByWindow: [String: String] = [:]
    private var pixel: [String: PixelGeometry] = [:]
    private var zoom: [String: ZoomGeometry] = [:]
    private var desktop: (displayId: CGDirectDisplayID, geometry: PixelGeometry, at: Date)?
    private var desktopByDisplay: [CGDirectDisplayID: (geometry: PixelGeometry, at: Date)] = [:]
    public static let capacity = 64

    public init() {}

    static func key(_ pid: pid_t, _ windowId: CGWindowID) -> String { "\(pid):\(windowId)" }

    public func nextId() -> String {
        lock.lock(); defer { lock.unlock() }
        counter &+= 1
        return String(format: "s%08x", counter)
    }

    /// Stores a snapshot and makes it the current one for its window.
    public func register(_ snap: WindowSnapshot) {
        lock.lock(); defer { lock.unlock() }
        byId[snap.id] = snap
        order.append(snap.id)
        latestByWindow[Self.key(snap.pid, snap.windowId)] = snap.id
        while order.count > Self.capacity {
            let old = order.removeFirst()
            byId.removeValue(forKey: old)
        }
    }

    public func snapshot(id: String) -> WindowSnapshot? {
        lock.lock(); defer { lock.unlock() }
        return byId[id]
    }

    public func latest(pid: pid_t, windowId: CGWindowID) -> WindowSnapshot? {
        lock.lock(); defer { lock.unlock() }
        guard let id = latestByWindow[Self.key(pid, windowId)] else { return nil }
        return byId[id]
    }

    public func isCurrent(_ snap: WindowSnapshot) -> Bool {
        lock.lock(); defer { lock.unlock() }
        return latestByWindow[Self.key(snap.pid, snap.windowId)] == snap.id
    }

    /// Parses `s0000002a:11`.
    public static func parseToken(_ token: String) -> (snapshotId: String, index: Int)? {
        let parts = token.trimmingCharacters(in: .whitespaces).split(separator: ":", omittingEmptySubsequences: false)
        guard parts.count == 2, !parts[1].isEmpty, parts[1].allSatisfy({ $0.isASCII && $0.isNumber }),
              let i = Int(parts[1]) else { return nil }
        let id = String(parts[0]).lowercased()
        guard id.count == 9, id.hasPrefix("s"), id.dropFirst().allSatisfy({ $0.isHexDigit }) else { return nil }
        return (id, i)
    }

    /// Resolves a token to its snapshot and element. Throws `invalid_element_token`, `unknown_snapshot`
    /// (expired or from another driver run), `stale_snapshot` (the window was read again since) or
    /// `element_not_found`.
    public func resolve(token: String) throws -> (WindowSnapshot, ElementRef) {
        guard let (id, index) = Self.parseToken(token) else {
            throw ToolError("invalid_element_token", "element_token must look like s0000002a:11")
        }
        guard let snap = snapshot(id: id) else {
            throw ToolError("unknown_snapshot", "snapshot \(id) is unknown or expired; call get_window_state again")
        }
        guard isCurrent(snap) else {
            throw ToolError("stale_snapshot", "snapshot \(id) was replaced by a newer read of this window; use the tokens from the latest get_window_state")
        }
        guard let el = snap.element(index) else {
            throw ToolError("element_not_found", "snapshot \(id) has no element [\(index)]")
        }
        return (snap, el)
    }

    // MARK: geometries

    public func setPixelGeometry(pid: pid_t, windowId: CGWindowID, _ g: PixelGeometry) {
        lock.lock(); defer { lock.unlock() }
        pixel[Self.key(pid, windowId)] = g
    }

    /// The last window screenshot's geometry. Used to map `x, y` window pixels to global points.
    public func pixelGeometry(pid: pid_t, windowId: CGWindowID) -> PixelGeometry? {
        lock.lock(); defer { lock.unlock() }
        return pixel[Self.key(pid, windowId)]
    }

    public func setZoomGeometry(pid: pid_t, windowId: CGWindowID, _ z: ZoomGeometry) {
        lock.lock(); defer { lock.unlock() }
        zoom[Self.key(pid, windowId)] = z
    }

    public func zoomGeometry(pid: pid_t, windowId: CGWindowID) -> ZoomGeometry? {
        lock.lock(); defer { lock.unlock() }
        return zoom[Self.key(pid, windowId)]
    }

    public func setDesktopGeometry(displayId: CGDirectDisplayID, _ g: PixelGeometry) {
        lock.lock(); defer { lock.unlock() }
        let now = Date()
        desktop = (displayId, g, now)
        desktopByDisplay[displayId] = (g, now)
    }

    /// Desktop geometry for one display, observed within `maxAge` seconds. With `displayId == nil` it resolves
    /// only when exactly one display has a fresh observation, so pixels from one display's screenshot are never
    /// mapped through another display's geometry (several agents may share one daemon).
    /// Throws `no_screenshot_geometry` or `invalid_arguments` (ambiguous display).
    public func desktopGeometry(for displayId: CGDirectDisplayID?, maxAge: TimeInterval = 120) throws
        -> (displayId: CGDirectDisplayID, geometry: PixelGeometry) {
        lock.lock(); defer { lock.unlock() }
        let now = Date()
        let fresh = desktopByDisplay.filter { now.timeIntervalSince($0.value.at) <= maxAge }
        if let displayId {
            guard let hit = fresh[displayId] else {
                throw ToolError("no_screenshot_geometry", "Call get_desktop_state for display \(displayId) within \(Int(maxAge)) seconds of input")
            }
            return (displayId, hit.geometry)
        }
        guard !fresh.isEmpty else {
            throw ToolError("no_screenshot_geometry", "Call get_desktop_state within \(Int(maxAge)) seconds of input")
        }
        guard fresh.count == 1, let only = fresh.first else {
            throw ToolError.invalid("several displays were observed recently; pass target.display_id")
        }
        return (only.key, only.value.geometry)
    }

    /// The last get_desktop_state screenshot's geometry (desktop-scope `x, y` map through it).
    public func desktopGeometry() -> (displayId: CGDirectDisplayID, geometry: PixelGeometry, at: Date)? {
        lock.lock(); defer { lock.unlock() }
        return desktop
    }

    /// Test hook.
    public func reset() {
        lock.lock(); defer { lock.unlock() }
        byId = [:]; order = []; latestByWindow = [:]; pixel = [:]; zoom = [:]; desktop = nil; desktopByDisplay = [:]
    }
}
