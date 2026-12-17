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
    /// True when the AX tree walk was incomplete (read errors, timeout, or unresolved AXWindow).
    public let isPartial: Bool
    /// Signature paths of subtrees that had AX attribute read errors or incomplete child enumeration.
    public let incompleteSubtreeSignatures: Set<String>

    public init(id: String, pid: pid_t, windowId: CGWindowID, params: SnapshotParams, elements: [ElementRef],
                appName: String, windowTitle: String, windowFrame: CGRect, createdAt: Date = Date(),
                isPartial: Bool = false, incompleteSubtreeSignatures: Set<String> = [])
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
        self.isPartial = isPartial
        self.incompleteSubtreeSignatures = incompleteSubtreeSignatures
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

/// Target binding for a cached screenshot geometry record.
public enum ScreenshotScope: Equatable {
    case window(pid: pid_t, windowId: CGWindowID)
    case zoom(pid: pid_t, windowId: CGWindowID)
    case desktop(displayId: CGDirectDisplayID)
}

/// Geometry metadata stored per captured screenshot or zoom, bound by `screenshot_id`.
public struct ScreenshotRecord: Equatable {
    public var id: String
    public var scope: ScreenshotScope
    public var geometry: PixelGeometry
    /// Full window frame in global points at capture time (for window screenshots and zooms).
    public var windowFrame: CGRect?
    public var createdAt: Date

    public init(id: String, scope: ScreenshotScope, geometry: PixelGeometry, windowFrame: CGRect?, createdAt: Date = Date()) {
        self.id = id
        self.scope = scope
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
    private var screenshotCounter: UInt32 = UInt32.random(in: 0x100 ... 0xFFFF) << 8
    private var byId: [String: WindowSnapshot] = [:]
    private var order: [String] = []
    private var latestByWindow: [String: String] = [:]
    private var defaultWindowScreenshotId: [String: String] = [:]
    private var defaultZoomScreenshotId: [String: String] = [:]
    private var desktop: (displayId: CGDirectDisplayID, geometry: PixelGeometry, at: Date)?
    private var desktopByDisplay: [CGDirectDisplayID: (geometry: PixelGeometry, at: Date)] = [:]
    private let maxScreenshotsPerScope: Int
    private let maxScreenshotsTotal: Int
    private var screenshotsById: [String: ScreenshotRecord] = [:]
    private var screenshotOrder: [String] = []
    private var screenshotOrderByScope: [String: [String]] = [:]

    public static let capacity = 64
    public static let defaultMaxScreenshotsPerScope = 8
    public static let defaultMaxScreenshotsTotal = 128
    public static let defaultWindowScreenshotMaxAge: TimeInterval = 600
    public static let defaultDesktopScreenshotMaxAge: TimeInterval = 120

    public init(
        maxScreenshotsPerScope: Int = SnapshotStore.defaultMaxScreenshotsPerScope,
        maxScreenshotsTotal: Int = SnapshotStore.defaultMaxScreenshotsTotal
    ) {
        self.maxScreenshotsPerScope = max(1, maxScreenshotsPerScope)
        self.maxScreenshotsTotal = max(1, maxScreenshotsTotal)
    }

    static func key(_ pid: pid_t, _ windowId: CGWindowID) -> String { "\(pid):\(windowId)" }

    private static func scopeKey(_ scope: ScreenshotScope) -> String {
        switch scope {
        case .window(let pid, let wid): return "w:\(pid):\(wid)"
        case .zoom(let pid, let wid): return "z:\(pid):\(wid)"
        case .desktop(let did): return "d:\(did)"
        }
    }

    public func nextId() -> String {
        lock.lock(); defer { lock.unlock() }
        counter &+= 1
        return String(format: "s%08x", counter)
    }

    /// Stores a snapshot and makes it the current one for its window unless it is partial and would overwrite
    /// an existing trusted (complete) snapshot.
    public func register(_ snap: WindowSnapshot) {
        _ = registerSnapshot(snap)
    }

    /// Stores a snapshot and returns `true` if it became the current snapshot for its window.
    /// Partial snapshots never replace an existing trusted (non-partial) snapshot.
    @discardableResult
    public func registerSnapshot(_ snap: WindowSnapshot) -> Bool {
        lock.lock(); defer { lock.unlock() }
        let k = Self.key(snap.pid, snap.windowId)
        if snap.isPartial,
           let existingId = latestByWindow[k],
           let existing = byId[existingId],
           !existing.isPartial
        {
            return false
        }
        byId[snap.id] = snap
        order.append(snap.id)
        latestByWindow[k] = snap.id
        while order.count > Self.capacity {
            let old = order.removeFirst()
            byId.removeValue(forKey: old)
        }
        return true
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

    // MARK: geometries & per-screenshot binding

    private func clearDefaultScreenshotLocked(key: String, fromZoom: Bool) {
        if fromZoom {
            defaultZoomScreenshotId.removeValue(forKey: key)
        } else {
            defaultWindowScreenshotId.removeValue(forKey: key)
        }
    }

    private func clearDefaultReferencesLocked(for screenshotId: String, scope: ScreenshotScope? = nil) {
        if let scope {
            switch scope {
            case .window(let pid, let wid):
                let k = Self.key(pid, wid)
                if defaultWindowScreenshotId[k] == screenshotId {
                    defaultWindowScreenshotId.removeValue(forKey: k)
                }
            case .zoom(let pid, let wid):
                let k = Self.key(pid, wid)
                if defaultZoomScreenshotId[k] == screenshotId {
                    defaultZoomScreenshotId.removeValue(forKey: k)
                }
            case .desktop:
                break
            }
            return
        }
        defaultWindowScreenshotId = defaultWindowScreenshotId.filter { $0.value != screenshotId }
        defaultZoomScreenshotId = defaultZoomScreenshotId.filter { $0.value != screenshotId }
    }

    private func purgeOtherPidRecordsLocked(windowId: CGWindowID, keepingPid pid: pid_t) {
        var evictedIds: [String] = []
        for (id, record) in screenshotsById {
            switch record.scope {
            case .window(let rPid, let rWid) where rWid == windowId && rPid != pid:
                evictedIds.append(id)
            case .zoom(let rPid, let rWid) where rWid == windowId && rPid != pid:
                evictedIds.append(id)
            default:
                break
            }
        }
        for id in evictedIds {
            if let old = screenshotsById.removeValue(forKey: id) {
                clearDefaultReferencesLocked(for: id, scope: old.scope)
                let oldKey = Self.scopeKey(old.scope)
                if let idx = screenshotOrderByScope[oldKey]?.firstIndex(of: id) {
                    screenshotOrderByScope[oldKey]?.remove(at: idx)
                    if screenshotOrderByScope[oldKey]?.isEmpty == true {
                        screenshotOrderByScope.removeValue(forKey: oldKey)
                    }
                }
            }
        }
        if !evictedIds.isEmpty {
            let evictedSet = Set(evictedIds)
            screenshotOrder.removeAll { evictedSet.contains($0) }
        }
        let suffix = ":\(windowId)"
        let keepKey = Self.key(pid, windowId)
        defaultWindowScreenshotId = defaultWindowScreenshotId.filter { !($0.key.hasSuffix(suffix) && $0.key != keepKey) }
        defaultZoomScreenshotId = defaultZoomScreenshotId.filter { !($0.key.hasSuffix(suffix) && $0.key != keepKey) }
    }

    private func lookupDefaultScreenshot(
        pid: pid_t,
        windowId: CGWindowID,
        fromZoom: Bool,
        maxAge: TimeInterval,
        now: Date
    ) throws -> ScreenshotRecord {
        lock.lock(); defer { lock.unlock() }
        let k = Self.key(pid, windowId)
        let missingMessage = fromZoom ? "Call zoom first" : "Call get_window_state with a screenshot first"
        guard let id = fromZoom ? defaultZoomScreenshotId[k] : defaultWindowScreenshotId[k],
              let record = screenshotsById[id]
        else {
            clearDefaultScreenshotLocked(key: k, fromZoom: fromZoom)
            throw ToolError("no_screenshot_geometry", missingMessage)
        }
        let expectedScope: ScreenshotScope = fromZoom ? .zoom(pid: pid, windowId: windowId) : .window(pid: pid, windowId: windowId)
        guard record.scope == expectedScope else {
            clearDefaultScreenshotLocked(key: k, fromZoom: fromZoom)
            throw ToolError("no_screenshot_geometry", missingMessage)
        }
        guard now.timeIntervalSince(record.createdAt) <= maxAge else {
            clearDefaultScreenshotLocked(key: k, fromZoom: fromZoom)
            throw ToolError("no_screenshot_geometry", "Screenshot geometry expired; capture a new screenshot first")
        }
        return record
    }

    private func storeScreenshotLocked(
        scope: ScreenshotScope,
        geometry: PixelGeometry,
        windowFrame: CGRect?,
        createdAt: Date
    ) -> String {
        screenshotCounter &+= 1
        let id = String(format: "img%08x", screenshotCounter)
        let record = ScreenshotRecord(
            id: id,
            scope: scope,
            geometry: geometry,
            windowFrame: windowFrame,
            createdAt: createdAt
        )
        let sKey = Self.scopeKey(scope)
        screenshotsById[id] = record
        screenshotOrder.append(id)
        screenshotOrderByScope[sKey, default: []].append(id)

        while let list = screenshotOrderByScope[sKey], list.count > maxScreenshotsPerScope {
            let evicted = screenshotOrderByScope[sKey]!.removeFirst()
            let removed = screenshotsById.removeValue(forKey: evicted)
            clearDefaultReferencesLocked(for: evicted, scope: removed?.scope)
            if let idx = screenshotOrder.firstIndex(of: evicted) {
                screenshotOrder.remove(at: idx)
            }
        }
        while screenshotOrder.count > maxScreenshotsTotal {
            let evicted = screenshotOrder.removeFirst()
            if let old = screenshotsById.removeValue(forKey: evicted) {
                clearDefaultReferencesLocked(for: evicted, scope: old.scope)
                let oldKey = Self.scopeKey(old.scope)
                if let idx = screenshotOrderByScope[oldKey]?.firstIndex(of: evicted) {
                    screenshotOrderByScope[oldKey]?.remove(at: idx)
                    if screenshotOrderByScope[oldKey]?.isEmpty == true {
                        screenshotOrderByScope.removeValue(forKey: oldKey)
                    }
                }
            } else {
                clearDefaultReferencesLocked(for: evicted)
            }
        }
        return id
    }

    /// Registers a window screenshot geometry in the bounded cache and updates the default window screenshot ID.
    @discardableResult
    public func registerWindowScreenshot(
        pid: pid_t,
        windowId: CGWindowID,
        geometry: PixelGeometry,
        createdAt: Date = Date()
    ) -> String {
        lock.lock(); defer { lock.unlock() }
        purgeOtherPidRecordsLocked(windowId: windowId, keepingPid: pid)
        let id = storeScreenshotLocked(
            scope: .window(pid: pid, windowId: windowId),
            geometry: geometry,
            windowFrame: geometry.frame,
            createdAt: createdAt
        )
        defaultWindowScreenshotId[Self.key(pid, windowId)] = id
        return id
    }

    /// Registers a zoom screenshot geometry in the bounded cache and updates the default zoom screenshot ID.
    @discardableResult
    public func registerZoomScreenshot(
        pid: pid_t,
        windowId: CGWindowID,
        zoom z: ZoomGeometry
    ) -> String {
        lock.lock(); defer { lock.unlock() }
        purgeOtherPidRecordsLocked(windowId: windowId, keepingPid: pid)
        let id = storeScreenshotLocked(
            scope: .zoom(pid: pid, windowId: windowId),
            geometry: z.geometry,
            windowFrame: z.windowFrame,
            createdAt: z.createdAt
        )
        defaultZoomScreenshotId[Self.key(pid, windowId)] = id
        return id
    }

    /// Registers a desktop screenshot geometry in the bounded cache and updates the latest display geometry.
    @discardableResult
    public func registerDesktopScreenshot(
        displayId: CGDirectDisplayID,
        geometry: PixelGeometry,
        createdAt: Date = Date()
    ) -> String {
        lock.lock(); defer { lock.unlock() }
        desktop = (displayId, geometry, createdAt)
        desktopByDisplay[displayId] = (geometry, createdAt)
        return storeScreenshotLocked(
            scope: .desktop(displayId: displayId),
            geometry: geometry,
            windowFrame: nil,
            createdAt: createdAt
        )
    }

    /// Looks up a cached screenshot geometry by `screenshot_id`.
    public func screenshot(id: String) -> ScreenshotRecord? {
        let normalized = id.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !normalized.isEmpty else { return nil }
        lock.lock(); defer { lock.unlock() }
        return screenshotsById[normalized]
    }

    /// Resolves window/zoom pixel geometry for input. When `screenshotId` is provided, binds strictly to that
    /// cached screenshot (throwing `invalid_arguments` if unknown, expired, mismatched, or conflicting with an
    /// explicit `from_zoom`); when omitted, falls back to the latest cached window/zoom geometry.
    public func resolvePixelGeometry(
        screenshotId: String?,
        pid: pid_t,
        windowId: CGWindowID,
        currentBounds: CGRect,
        fromZoom: Bool,
        explicitFromZoom: Bool? = nil,
        maxAge: TimeInterval = SnapshotStore.defaultWindowScreenshotMaxAge,
        now: Date = Date(),
        translate: (PixelGeometry, CGRect?, CGRect) throws -> PixelGeometry
    ) throws -> PixelGeometry {
        if let rawId = screenshotId {
            guard let record = screenshot(id: rawId) else {
                throw ToolError.invalid("screenshot_id '\(rawId)' is unknown or expired; call get_window_state or zoom again")
            }
            guard now.timeIntervalSince(record.createdAt) <= maxAge else {
                throw ToolError.invalid("screenshot_id '\(rawId)' has expired; call get_window_state or zoom again")
            }
            switch record.scope {
            case .window(let rPid, let rWid):
                guard rPid == pid && rWid == windowId else {
                    throw ToolError.invalid("screenshot_id '\(rawId)' belongs to pid \(rPid) window \(rWid), not pid \(pid) window \(windowId); call get_window_state again")
                }
                if explicitFromZoom == true {
                    throw ToolError.invalid("screenshot_id '\(rawId)' is a window screenshot, not a zoom screenshot; omit from_zoom or call zoom again")
                }
                return try translate(record.geometry, record.windowFrame ?? record.geometry.frame, currentBounds)
            case .zoom(let rPid, let rWid):
                guard rPid == pid && rWid == windowId else {
                    throw ToolError.invalid("screenshot_id '\(rawId)' belongs to pid \(rPid) window \(rWid), not pid \(pid) window \(windowId); call zoom again")
                }
                if explicitFromZoom == false {
                    throw ToolError.invalid("screenshot_id '\(rawId)' is a zoom screenshot; pass from_zoom:true or omit from_zoom")
                }
                return try translate(record.geometry, record.windowFrame, currentBounds)
            case .desktop:
                throw ToolError.invalid("screenshot_id '\(rawId)' is a desktop screenshot, not pid \(pid) window \(windowId); call get_window_state again")
            }
        }

        let record = try lookupDefaultScreenshot(
            pid: pid,
            windowId: windowId,
            fromZoom: fromZoom,
            maxAge: maxAge,
            now: now
        )
        if fromZoom {
            return try translate(record.geometry, record.windowFrame, currentBounds)
        }
        return try translate(record.geometry, record.windowFrame ?? record.geometry.frame, currentBounds)
    }

    /// Resolves desktop pixel geometry for input. When `screenshotId` is provided, validates it is a fresh
    /// desktop screenshot matching any requested `displayId`; when omitted, uses `fallback`.
    public func resolveDesktopPixelGeometry(
        screenshotId: String?,
        displayId: CGDirectDisplayID?,
        fallback: PixelGeometry?,
        maxAge: TimeInterval = SnapshotStore.defaultDesktopScreenshotMaxAge,
        now: Date = Date()
    ) throws -> PixelGeometry {
        if let rawId = screenshotId {
            guard let record = screenshot(id: rawId) else {
                throw ToolError.invalid("screenshot_id '\(rawId)' is unknown or expired; call get_desktop_state again")
            }
            guard now.timeIntervalSince(record.createdAt) <= maxAge else {
                throw ToolError.invalid("screenshot_id '\(rawId)' has expired; call get_desktop_state again")
            }
            guard case .desktop(let rDisplayId) = record.scope else {
                throw ToolError.invalid("screenshot_id '\(rawId)' is not a desktop screenshot; call get_desktop_state again")
            }
            if let displayId, rDisplayId != displayId {
                throw ToolError.invalid("screenshot_id '\(rawId)' belongs to display \(rDisplayId), not display \(displayId); call get_desktop_state again")
            }
            return record.geometry
        }
        guard let fallback else {
            throw ToolError("no_screenshot_geometry", "Call get_desktop_state first")
        }
        return fallback
    }

    public func setPixelGeometry(pid: pid_t, windowId: CGWindowID, _ g: PixelGeometry) {
        lock.lock(); defer { lock.unlock() }
        purgeOtherPidRecordsLocked(windowId: windowId, keepingPid: pid)
        let k = Self.key(pid, windowId)
        if let id = defaultWindowScreenshotId[k],
           var existing = screenshotsById[id],
           existing.scope == .window(pid: pid, windowId: windowId)
        {
            existing.geometry = g
            existing.windowFrame = g.frame
            screenshotsById[id] = existing
            return
        }
        let id = storeScreenshotLocked(
            scope: .window(pid: pid, windowId: windowId),
            geometry: g,
            windowFrame: g.frame,
            createdAt: Date()
        )
        defaultWindowScreenshotId[k] = id
    }

    /// The last window screenshot's geometry, bounded by eviction and `maxAge`. Used to map `x, y` window pixels to global points.
    public func pixelGeometry(
        pid: pid_t,
        windowId: CGWindowID,
        maxAge: TimeInterval = SnapshotStore.defaultWindowScreenshotMaxAge,
        now: Date = Date()
    ) -> PixelGeometry? {
        lock.lock(); defer { lock.unlock() }
        let k = Self.key(pid, windowId)
        guard let id = defaultWindowScreenshotId[k] else { return nil }
        guard let record = screenshotsById[id],
              record.scope == .window(pid: pid, windowId: windowId),
              now.timeIntervalSince(record.createdAt) <= maxAge
        else {
            defaultWindowScreenshotId.removeValue(forKey: k)
            return nil
        }
        return record.geometry
    }

    public func setZoomGeometry(pid: pid_t, windowId: CGWindowID, _ z: ZoomGeometry) {
        lock.lock(); defer { lock.unlock() }
        purgeOtherPidRecordsLocked(windowId: windowId, keepingPid: pid)
        let k = Self.key(pid, windowId)
        if let id = defaultZoomScreenshotId[k],
           var existing = screenshotsById[id],
           existing.scope == .zoom(pid: pid, windowId: windowId)
        {
            existing.geometry = z.geometry
            existing.windowFrame = z.windowFrame
            screenshotsById[id] = existing
            return
        }
        let id = storeScreenshotLocked(
            scope: .zoom(pid: pid, windowId: windowId),
            geometry: z.geometry,
            windowFrame: z.windowFrame,
            createdAt: z.createdAt
        )
        defaultZoomScreenshotId[k] = id
    }

    public func zoomGeometry(
        pid: pid_t,
        windowId: CGWindowID,
        maxAge: TimeInterval = SnapshotStore.defaultWindowScreenshotMaxAge,
        now: Date = Date()
    ) -> ZoomGeometry? {
        lock.lock(); defer { lock.unlock() }
        let k = Self.key(pid, windowId)
        guard let id = defaultZoomScreenshotId[k] else { return nil }
        guard let record = screenshotsById[id],
              record.scope == .zoom(pid: pid, windowId: windowId),
              now.timeIntervalSince(record.createdAt) <= maxAge
        else {
            defaultZoomScreenshotId.removeValue(forKey: k)
            return nil
        }
        return ZoomGeometry(geometry: record.geometry, windowFrame: record.windowFrame, createdAt: record.createdAt)
    }

    /// Removes default window and/or zoom screenshot IDs for `windowId`. When `pid` is `nil`, removes defaults
    /// for `windowId` across all pids.
    public func invalidateWindowGeometry(
        pid: pid_t? = nil,
        windowId: CGWindowID,
        includeWindow: Bool = true,
        includeZoom: Bool = true
    ) {
        lock.lock(); defer { lock.unlock() }
        if let pid {
            let k = Self.key(pid, windowId)
            if includeWindow {
                defaultWindowScreenshotId.removeValue(forKey: k)
            }
            if includeZoom {
                defaultZoomScreenshotId.removeValue(forKey: k)
            }
            return
        }
        let suffix = ":\(windowId)"
        if includeWindow {
            defaultWindowScreenshotId = defaultWindowScreenshotId.filter { !$0.key.hasSuffix(suffix) }
        }
        if includeZoom {
            defaultZoomScreenshotId = defaultZoomScreenshotId.filter { !$0.key.hasSuffix(suffix) }
        }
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
        byId = [:]; order = []; latestByWindow = [:]; defaultWindowScreenshotId = [:]; defaultZoomScreenshotId = [:]
        desktop = nil; desktopByDisplay = [:]
        screenshotsById = [:]; screenshotOrder = []; screenshotOrderByScope = [:]
    }
}
