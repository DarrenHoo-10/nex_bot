import AppKit
import ApplicationServices
import CoreGraphics
import Foundation

/// Observation tools (owner: observe area):
/// `list_windows`, `get_window_state`, `get_desktop_state`, `zoom`, `verify_state`.
public enum ObserveTools {
    public static var all: [ToolSpec] {
        [listWindows, getWindowState, getDesktopState, zoom, verifyState]
    }

    // MARK: helpers

    private static func round4(_ v: Double) -> Double {
        (v * 10000.0).rounded() / 10000.0
    }

    private static func resolveMaxDimension(_ args: ToolArgs, defaultValue: Int) throws -> Int {
        let imgDim = try args.int("max_image_dimension")
        let dim = try args.int("max_dimension")
        if let imgDim, imgDim < 0 {
            throw ToolError.invalid("max_image_dimension must be >= 0")
        }
        if let dim, dim < 0 {
            throw ToolError.invalid("max_dimension must be >= 0")
        }
        switch (imgDim, dim) {
        case (nil, nil):
            return defaultValue
        case (let a?, nil):
            return a
        case (nil, let b?):
            return b
        case (let a?, let b?):
            if a == 0 { return b }
            if b == 0 { return a }
            return min(a, b)
        }
    }

    private static func resolveDisplayId(_ args: ToolArgs) throws -> CGDirectDisplayID? {
        guard args.has("display_id") else { return nil }
        if let s = try? args.string("display_id") {
            let low = s.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            if low == "primary" || low == "main" { return CGMainDisplayID() }
            if let n = UInt32(low) { return n }
            throw ToolError.invalid("display_id must be 'primary' or a display number")
        }
        if let i = try args.int("display_id"), i >= 0 {
            return CGDirectDisplayID(i)
        }
        throw ToolError.invalid("display_id must be 'primary' or a non-negative integer")
    }

    /// Outcome of reconciling a window's current frame against cached screenshot pixel geometry.
    public enum GeometryReconcileResult: Equatable {
        /// No cached screenshot geometry exists for this window.
        case none
        /// Cached geometry size still matches current window bounds (updated in-place when translated).
        case valid(geometry: PixelGeometry, translated: Bool)
        /// Window size changed since the cached screenshot; pixel coordinates must not be emitted.
        case resized
    }

    /// Reconciles cached window pixel geometry (and zoom geometry) against `currentFrame`.
    /// Pure translation updates both cached geometries in place so observation and input share the new origin;
    /// size changes return `.resized` without synthesizing invalid pixel coordinates.
    public static func reconcileCachedGeometry(
        pid: pid_t,
        windowId: CGWindowID,
        currentFrame: CGRect,
        store: SnapshotStore = .shared,
        sizeTolerance: CGFloat = 2.0
    ) -> GeometryReconcileResult {
        guard let existing = store.pixelGeometry(pid: pid, windowId: windowId) else {
            return .none
        }
        let dw = abs(existing.frame.width - currentFrame.width)
        let dh = abs(existing.frame.height - currentFrame.height)
        guard dw <= sizeTolerance && dh <= sizeTolerance else {
            store.invalidateWindowGeometry(pid: pid, windowId: windowId, includeWindow: true, includeZoom: true)
            return .resized
        }
        let dx = currentFrame.minX - existing.frame.minX
        let dy = currentFrame.minY - existing.frame.minY
        let moved = abs(dx) > 0.01 || abs(dy) > 0.01 || dw > 0.01 || dh > 0.01
        if moved {
            let updated = PixelGeometry(frame: currentFrame, imageSize: existing.imageSize)
            store.setPixelGeometry(pid: pid, windowId: windowId, updated)
            if var zoom = store.zoomGeometry(pid: pid, windowId: windowId) {
                zoom.geometry.frame = zoom.geometry.frame.offsetBy(dx: dx, dy: dy)
                zoom.windowFrame = zoom.windowFrame?.offsetBy(dx: dx, dy: dy)
                store.setZoomGeometry(pid: pid, windowId: windowId, zoom)
            }
            return .valid(geometry: updated, translated: true)
        }
        return .valid(geometry: existing, translated: false)
    }

    /// Stores a newly captured window pixel geometry in the bounded per-screenshot cache (returning its
    /// `screenshot_id`), updates the latest window geometry, and shifts any cached zoom geometry if the
    /// window only translated.
    @discardableResult
    public static func recordCapturedGeometry(
        pid: pid_t,
        windowId: CGWindowID,
        geometry: PixelGeometry,
        store: SnapshotStore = .shared,
        sizeTolerance: CGFloat = 2.0
    ) -> String {
        if let previous = store.pixelGeometry(pid: pid, windowId: windowId) {
            let dw = abs(previous.frame.width - geometry.frame.width)
            let dh = abs(previous.frame.height - geometry.frame.height)
            if dw > sizeTolerance || dh > sizeTolerance {
                store.invalidateWindowGeometry(pid: pid, windowId: windowId, includeWindow: false, includeZoom: true)
            } else {
                let dx = geometry.frame.minX - previous.frame.minX
                let dy = geometry.frame.minY - previous.frame.minY
                if (abs(dx) > 0.01 || abs(dy) > 0.01),
                   var zoom = store.zoomGeometry(pid: pid, windowId: windowId)
                {
                    zoom.geometry.frame = zoom.geometry.frame.offsetBy(dx: dx, dy: dy)
                    zoom.windowFrame = zoom.windowFrame?.offsetBy(dx: dx, dy: dy)
                    store.setZoomGeometry(pid: pid, windowId: windowId, zoom)
                }
            }
        }
        return store.registerWindowScreenshot(pid: pid, windowId: windowId, geometry: geometry)
    }

    /// Matches AXWindow candidates to CGWindowList `WindowInfo`s:
    /// 1. Exact non-zero `CGWindowID` match always takes precedence.
    /// 2. Candidates with a known non-zero ID that does not match are NEVER eligible for frame fallback.
    /// 3. Frame fallback (`< 2pt` per edge) is allowed only for candidates with unknown ID (`0`) when the
    ///    mapping between unmatched windows and compatible unknown-ID candidates is strictly one-to-one
    ///    (and non-empty titles do not conflict).
    public static func matchAXWindowsByIdOrUniqueFrame<T>(
        windows: [WindowInfo],
        candidates: [(id: CGWindowID, frame: CGRect?, title: String, payload: T)]
    ) -> [CGWindowID: T] {
        var byId: [CGWindowID: T] = [:]
        var unknownCandidates: [(idx: Int, frame: CGRect, title: String, payload: T)] = []

        for (idx, c) in candidates.enumerated() {
            if c.id != 0 {
                if byId[c.id] == nil {
                    byId[c.id] = c.payload
                }
            } else if let f = c.frame {
                unknownCandidates.append((idx: idx, frame: f, title: c.title, payload: c.payload))
            }
        }

        var result: [CGWindowID: T] = [:]
        var unmatchedWindows: [WindowInfo] = []
        for w in windows {
            if let exact = byId[w.windowId] {
                result[w.windowId] = exact
            } else {
                unmatchedWindows.append(w)
            }
        }

        guard !unmatchedWindows.isEmpty, !unknownCandidates.isEmpty else {
            return result
        }

        func frameMatches(_ a: CGRect, _ b: CGRect) -> Bool {
            abs(a.minX - b.minX) < 2 && abs(a.minY - b.minY) < 2
                && abs(a.width - b.width) < 2 && abs(a.height - b.height) < 2
        }

        // For each unmatched window, find all compatible unknown-ID candidates.
        var matchesByWindow: [CGWindowID: [Int]] = [:]
        var claimCountByCandidate: [Int: Int] = [:]

        for w in unmatchedWindows {
            var compatible = unknownCandidates.filter { c in
                guard frameMatches(c.frame, w.bounds) else { return false }
                if !w.title.isEmpty && !c.title.isEmpty && c.title != w.title {
                    return false
                }
                return true
            }
            if compatible.count > 1 && !w.title.isEmpty {
                let exactTitle = compatible.filter { $0.title == w.title }
                if !exactTitle.isEmpty {
                    compatible = exactTitle
                }
            }
            let idxs = compatible.map(\.idx)
            matchesByWindow[w.windowId] = idxs
            for idx in idxs {
                claimCountByCandidate[idx, default: 0] += 1
            }
        }

        let unknownByIdx = Dictionary(uniqueKeysWithValues: unknownCandidates.map { ($0.idx, $0.payload) })
        for w in unmatchedWindows {
            guard let idxs = matchesByWindow[w.windowId],
                  idxs.count == 1,
                  let onlyIdx = idxs.first,
                  claimCountByCandidate[onlyIdx] == 1,
                  let payload = unknownByIdx[onlyIdx]
            else {
                continue
            }
            result[w.windowId] = payload
        }
        return result
    }

    /// Resolves the `AXWindow` for `(pid, windowId)` with bounded messaging timeout and safe fallback rules
    /// (excluding any AXWindow with a conflicting non-zero `CGWindowID`).
    internal static func resolveAXWindow(
        pid: pid_t,
        windowId: CGWindowID,
        windowInfo: WindowInfo? = nil,
        timeoutSec: Float = 0.5
    ) -> AXNode? {
        let appEl = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(appEl, max(AXSafeReader.minMessagingTimeoutSec, timeoutSec))
        let axWindows = AXNode(appEl).allWindows
        guard !axWindows.isEmpty else { return nil }

        var indexedWindows: [(node: AXNode, id: CGWindowID)] = []
        indexedWindows.reserveCapacity(axWindows.count)
        var hasUnknown = false
        for axW in axWindows {
            let id = axW.windowID
            if id == windowId {
                return axW
            }
            if id == 0 {
                hasUnknown = true
            }
            indexedWindows.append((node: axW, id: id))
        }
        guard hasUnknown else { return nil }

        var wins = WindowList.list(onScreenOnly: false, pid: pid)
        if !wins.contains(where: { $0.windowId == windowId }) {
            if let info = windowInfo ?? WindowList.find(windowId: windowId), info.pid == pid {
                wins.append(info)
            } else {
                return nil
            }
        }

        let candidates: [(id: CGWindowID, frame: CGRect?, title: String, payload: AXNode)] = indexedWindows.map { item in
            if item.id != 0 {
                return (id: item.id, frame: nil, title: "", payload: item.node)
            }
            AXUIElementSetMessagingTimeout(item.node.element, max(AXSafeReader.minMessagingTimeoutSec, timeoutSec))
            return (id: 0, frame: item.node.frame, title: item.node.title, payload: item.node)
        }
        return matchAXWindowsByIdOrUniqueFrame(windows: wins, candidates: candidates)[windowId]
    }

    /// Reads `kAXMinimizedAttribute` and fallback AX title per window for a set of pids (best-effort, short timeout).
    private static func axWindowHints(for windows: [WindowInfo]) -> (minimized: [CGWindowID: Bool], titles: [CGWindowID: String]) {
        guard AXPermission.trusted else { return ([:], [:]) }
        var byPid: [pid_t: [WindowInfo]] = [:]
        for w in windows { byPid[w.pid, default: []].append(w) }

        var minimized: [CGWindowID: Bool] = [:]
        var titles: [CGWindowID: String] = [:]
        for (pid, wins) in byPid {
            let appEl = AXUIElementCreateApplication(pid)
            AXUIElementSetMessagingTimeout(appEl, 0.25)
            let axWindows = AXNode(appEl).allWindows
            guard !axWindows.isEmpty else { continue }

            let candidates: [(id: CGWindowID, frame: CGRect?, title: String, payload: AXNode)] = axWindows.map { axW in
                let id = axW.windowID
                if id != 0 {
                    return (id: id, frame: nil, title: "", payload: axW)
                }
                AXUIElementSetMessagingTimeout(axW.element, 0.25)
                return (id: 0, frame: axW.frame, title: axW.title, payload: axW)
            }
            let matchedById = matchAXWindowsByIdOrUniqueFrame(windows: wins, candidates: candidates)
            for w in wins {
                if let matched = matchedById[w.windowId] {
                    if let m = matched.bool(kAXMinimizedAttribute) {
                        minimized[w.windowId] = m
                    }
                    if w.title.isEmpty {
                        let t = matched.title
                        if !t.isEmpty { titles[w.windowId] = t }
                    }
                }
            }
        }
        return (minimized, titles)
    }

    private static func screenshotJSON(_ shot: CapturedImage?, screenshotId: String? = nil) -> JSONValue {
        guard let shot else { return .null }
        var obj: [String: JSONValue] = [
            "width": .int(shot.width),
            "height": .int(shot.height),
            "scale_x": .double(round4(shot.geometry.scaleX)),
            "scale_y": .double(round4(shot.geometry.scaleY)),
        ]
        if let screenshotId {
            obj["screenshot_id"] = .string(screenshotId)
        }
        return .object(obj)
    }

    /// Commits a completed window observation to `store` and builds the `get_window_state` result.
    /// Guarantees that cancelled observations never publish screenshot geometry or register snapshots,
    /// partial AX walks never produce deterministic deletion diffs, and partial walks never replace
    /// an existing trusted (complete) snapshot.
    static func finalizeWindowObservation(
        windowInfo: WindowInfo,
        resolvedTitle: String,
        includeTree: Bool,
        axWindowResolved: Bool,
        params: SnapshotParams,
        since: String?,
        query: String?,
        treeFormat: String,
        captured: CapturedImage?,
        walk: AXTreeWalkResult?,
        initialDegradedReasons: [String],
        store: SnapshotStore = .shared,
        isCancelled: () -> Bool = { Task.isCancelled }
    ) throws -> ToolResult {
        if isCancelled() || walk?.truncationReason == "cancelled" {
            throw ToolError("user_aborted", "get_window_state cancelled")
        }

        let pid = windowInfo.pid
        let windowId = windowInfo.windowId
        var degradedReasons = initialDegradedReasons
        if let walk {
            for reason in walk.degradedReasons where !degradedReasons.contains(reason) {
                degradedReasons.append(reason)
            }
        }

        let elements = walk?.elements ?? []
        let truncated = walk?.truncated ?? false
        let truncationReason = walk?.truncationReason
        let isPartial = includeTree && (!axWindowResolved || (walk?.isPartial ?? true))
        // A max_elements cut is the caller's own limit, not a failed read: the shorter snapshot is still the
        // freshest view and replaces the previous one (the diff below still skips it). Only read errors, timeouts,
        // cancellation or an unresolved window keep the earlier complete snapshot.
        let snapshotIsPartial = includeTree
            && (!axWindowResolved || (walk?.hasReadErrors ?? true) || (walk?.truncated == true && walk?.truncationReason != "max_elements"))

        var sinceResolution: SinceResolution? = nil
        var diffResult: SnapshotDiffResult? = nil
        var snapshotId: String? = nil
        var snapshotPreserved = false

        if includeTree {
            if let since {
                sinceResolution = SnapshotDiff.resolveSince(since, pid: pid, windowId: windowId, params: params, store: store)
            }
            if isCancelled() {
                throw ToolError("user_aborted", "get_window_state cancelled")
            }

            if axWindowResolved, let walk, walk.totalWalkedElements > 0 {
                let id = store.nextId()
                let snap = WindowSnapshot(
                    id: id,
                    pid: pid,
                    windowId: windowId,
                    params: params,
                    elements: elements,
                    appName: windowInfo.appName,
                    windowTitle: resolvedTitle,
                    windowFrame: windowInfo.bounds,
                    isPartial: snapshotIsPartial,
                    incompleteSubtreeSignatures: walk.incompleteSubtreeSignatures
                )
                if case .diff(let base) = sinceResolution {
                    if isPartial {
                        sinceResolution = .full(reason: "full:partial_walk")
                        diffResult = nil
                    } else {
                        let computed = SnapshotDiff.compute(base: base, current: snap)
                        if SnapshotDiff.shouldFallbackToFull(computed, currentElementCount: snap.elements.count) {
                            sinceResolution = .full(reason: "full:too_many_changes")
                            diffResult = nil
                        } else {
                            diffResult = computed
                        }
                    }
                }

                if isCancelled() {
                    throw ToolError("user_aborted", "get_window_state cancelled")
                }
                if store.registerSnapshot(snap) {
                    snapshotId = id
                } else {
                    snapshotId = nil
                    snapshotPreserved = true
                }
            } else {
                if case .diff = sinceResolution {
                    sinceResolution = .full(reason: "full:partial_walk")
                    diffResult = nil
                }
                snapshotId = nil
                if store.latest(pid: pid, windowId: windowId) != nil {
                    snapshotPreserved = true
                }
            }
        }

        if isCancelled() {
            throw ToolError("user_aborted", "get_window_state cancelled")
        }

        var screenshotId: String? = nil
        let coordGeometry: PixelGeometry?
        let geometryResized: Bool
        if let captured {
            screenshotId = recordCapturedGeometry(pid: pid, windowId: windowId, geometry: captured.geometry, store: store)
            coordGeometry = captured.geometry
            geometryResized = false
        } else {
            switch reconcileCachedGeometry(pid: pid, windowId: windowId, currentFrame: windowInfo.bounds, store: store) {
            case .valid(let geom, _):
                coordGeometry = geom
                geometryResized = false
            case .resized:
                coordGeometry = nil
                geometryResized = true
            case .none:
                coordGeometry = nil
                geometryResized = false
            }
        }

        let hasUsableTree = includeTree && axWindowResolved && snapshotId != nil && (walk?.totalWalkedElements ?? 0) > 0
        let hasUsableScreenshot = captured != nil
        let observationValid = hasUsableTree || hasUsableScreenshot

        let degradedReason: String? = degradedReasons.isEmpty ? nil : degradedReasons.joined(separator: ",")

        let header = TreeFormatter.formatHeader(
            appName: windowInfo.appName,
            windowTitle: resolvedTitle,
            pid: pid,
            windowId: windowId,
            snapshotId: snapshotId,
            elementCount: elements.count,
            truncated: truncated,
            truncationReason: truncationReason,
            screenshot: captured,
            screenshotId: screenshotId,
            coordinateGeometry: coordGeometry,
            geometryResized: geometryResized,
            degradedReason: degradedReason,
            sinceStatus: sinceResolution?.statusString,
            query: query,
            partial: isPartial,
            treeIncluded: includeTree,
            snapshotPreserved: snapshotPreserved
        )

        var textParts: [String] = [header]
        if includeTree && (treeFormat == "markdown" || treeFormat == "both") {
            if let diffResult {
                textParts.append(TreeFormatter.formatDiff(diffResult, geometry: coordGeometry))
            } else {
                textParts.append(TreeFormatter.formatTree(elements, geometry: coordGeometry))
            }
        }

        var structured: [String: JSONValue] = [
            "snapshot_id": .from(snapshotId),
            "pid": .int(Int(pid)),
            "window_id": .int(Int(windowId)),
            "app_name": .string(windowInfo.appName),
            "window_title": .string(resolvedTitle),
            "element_count": .int(elements.count),
            "truncated": .bool(truncated),
            "screenshot": screenshotJSON(captured, screenshotId: screenshotId),
            "window_frame": .rect(windowInfo.bounds),
            "observation_valid": .bool(observationValid),
        ]
        if let screenshotId { structured["screenshot_id"] = .string(screenshotId) }
        if isPartial { structured["partial"] = .bool(true) }
        if snapshotPreserved { structured["snapshot_preserved"] = .bool(true) }
        if let walk, walk.attributeReadErrorCount > 0 {
            structured["ax_attr_read_errors"] = .int(walk.attributeReadErrorCount)
        }
        if let walk, walk.incompleteChildrenCount > 0 {
            structured["ax_incomplete_children"] = .int(walk.incompleteChildrenCount)
        }
        if geometryResized { structured["screenshot_geometry_stale"] = .bool(true) }
        if let truncationReason { structured["truncation_reason"] = .string(truncationReason) }
        if let sinceStatus = sinceResolution?.statusString { structured["since_status"] = .string(sinceStatus) }
        if let diffResult {
            structured["since_base_id"] = .string(diffResult.baseId)
            structured["changed"] = .bool(diffResult.hasChanges)
            if !diffResult.reindexed.isEmpty {
                structured["reindexed"] = .array(diffResult.reindexed.map {
                    ["old_index": .int($0.oldIndex), "new_index": .int($0.newIndex)]
                })
            }
        }
        if let degradedReason { structured["degraded_reason"] = .string(degradedReason) }
        if includeTree && (treeFormat == "elements" || treeFormat == "both") {
            structured["elements"] = TreeFormatter.elementsJSON(elements, optionalSnapshotId: snapshotId, geometry: coordGeometry)
        }

        let images = captured.map { [ToolImage(mimeType: "image/jpeg", data: $0.jpeg)] } ?? []
        return .ok(textParts.joined(separator: "\n"), structured: .object(structured), images: images)
    }

    // MARK: 1. list_windows

    static let listWindows = ToolSpec(
        name: "list_windows",
        description: "List top-level macOS windows with pid, window_id, app_name, title, bounds, and on-screen status.",
        inputSchema: Schema.object([
            "pid": Schema.int("Only list windows belonging to this process ID (all layers)."),
            "on_screen_only": Schema.bool("Only list on-screen windows. Default true."),
            "app": Schema.string("Optional case-insensitive filter matching app name substring or exact bundle ID."),
        ]),
        isWrite: false
    ) { args in
        if Task.isCancelled {
            throw ToolError("user_aborted", "list_windows cancelled")
        }
        let pidInt = try args.int("pid")
        let pidFilter: pid_t?
        if let pidInt {
            guard pidInt > 0 else { throw ToolError.invalid("pid must be a positive integer") }
            try Apps.assertNotSelf(pid_t(pidInt))
            pidFilter = pid_t(pidInt)
        } else {
            pidFilter = nil
        }
        let onScreenOnly = try args.bool("on_screen_only") ?? true
        let appFilter = try args.string("app")?.trimmingCharacters(in: .whitespacesAndNewlines)

        let selfPid = ProcessInfo.processInfo.processIdentifier
        var windows = WindowList.list(onScreenOnly: onScreenOnly, pid: pidFilter)
            .filter { $0.pid != selfPid }

        if let appFilter, !appFilter.isEmpty {
            let low = appFilter.lowercased()
            windows = windows.filter { w in
                if w.appName.lowercased().contains(low) { return true }
                if let bundle = Apps.running(pid: w.pid)?.bundleIdentifier?.lowercased(), bundle == low {
                    return true
                }
                return false
            }
        }

        let hints = axWindowHints(for: windows)
        let enriched: [WindowInfo] = windows.map { w in
            if w.title.isEmpty, let axTitle = hints.titles[w.windowId] {
                var copy = w
                copy.title = axTitle
                return copy
            }
            return w
        }
        let structuredWindows: [JSONValue] = enriched.map { w in
            var obj = w.json.objectValue ?? [:]
            if let m = hints.minimized[w.windowId] {
                obj["is_minimized"] = .bool(m)
            }
            return .object(obj)
        }

        let text: String
        if enriched.isEmpty {
            text = "(no windows)"
        } else {
            text = enriched.map { TreeFormatter.formatWindowLine($0, isMinimized: hints.minimized[$0.windowId]) }
                .joined(separator: "\n")
        }
        return .ok(text, structured: ["windows": .array(structuredWindows)])
    }

    // MARK: 2. get_window_state

    static let getWindowState = ToolSpec(
        name: "get_window_state",
        description: "Snapshot a window's accessibility tree and/or screenshot. Returns compact Markdown with [N] element indices (tokens `<snapshot_id>:N`), optional `query` filter, and `since` incremental diffs.",
        inputSchema: Schema.object([
            "pid": Schema.int("Target process ID (from list_windows)."),
            "window_id": Schema.int("Target window ID (from list_windows)."),
            "target": Schema.anyObject("Alternative form: {kind:'window', pid, window_id}."),
            "query": Schema.string("Case-insensitive substring filter over role, label, value, and identifier; preserves ancestors without renumbering."),
            "max_elements": Schema.int("Maximum accessibility elements to collect. Default 250."),
            "max_depth": Schema.int("Maximum traversal depth from AXWindow. Default 25."),
            "include_screenshot": Schema.bool("Capture a JPEG screenshot of the window. Default true."),
            "include_accessibility_tree": Schema.bool("Walk the accessibility tree and create a new snapshot. Default true."),
            "since": Schema.string("Incremental diff against 'latest' or a previous snapshot_id of the same window with identical walk params."),
            "max_image_dimension": Schema.int("Long-edge pixel cap for screenshot (0 = native resolution). Default 1280."),
            "max_dimension": Schema.int("Alias for max_image_dimension (tighter positive cap wins if both given)."),
            "timeout_ms": Schema.int("Wall-clock budget in milliseconds for the accessibility tree walk. Default 2000."),
            "tree_format": Schema.enumeration(["markdown", "elements", "both"], "Tree representation: 'markdown' (default), 'elements', or 'both'."),
        ]),
        isWrite: false
    ) { args in
        if Task.isCancelled {
            throw ToolError("user_aborted", "get_window_state cancelled")
        }
        let target = try TargetResolver.resolve(args, allowDesktop: false)
        guard case .window(let pid, let windowId) = target else {
            throw ToolError.invalid("get_window_state requires a window target (pid + window_id)")
        }

        var includeScreenshot = try args.bool("include_screenshot") ?? true
        let includeTree = try args.bool("include_accessibility_tree") ?? true
        guard includeScreenshot || includeTree else {
            throw ToolError.invalid("include_screenshot and include_accessibility_tree cannot both be false")
        }

        let maxElements = try args.int("max_elements") ?? 250
        guard maxElements >= 1 else { throw ToolError.invalid("max_elements must be >= 1") }
        let maxDepth = try args.int("max_depth") ?? 25
        guard maxDepth >= 1 else { throw ToolError.invalid("max_depth must be >= 1") }
        let timeoutMs = try args.int("timeout_ms") ?? 2000
        guard timeoutMs >= 1, timeoutMs <= 120_000 else {
            throw ToolError.invalid("timeout_ms must be between 1 and 120000")
        }

        let maxImageDim = try resolveMaxDimension(args, defaultValue: ScreenCapture.defaultMaxDimension)
        let rawQuery = try args.string("query")?.trimmingCharacters(in: .whitespacesAndNewlines)
        let query: String? = (rawQuery?.isEmpty == false) ? rawQuery : nil
        let rawSince = try args.string("since")?.trimmingCharacters(in: .whitespacesAndNewlines)
        let since: String? = (rawSince?.isEmpty == false) ? rawSince : nil

        let treeFormat = try args.string("tree_format") ?? "markdown"
        guard treeFormat == "markdown" || treeFormat == "elements" || treeFormat == "both" else {
            throw ToolError.invalid("tree_format must be 'markdown', 'elements', or 'both'")
        }

        // Verify window existence and owner pid first (per spec).
        let windowInfo: WindowInfo
        do {
            windowInfo = try WindowList.require(pid: pid, windowId: windowId)
        } catch let error as ToolError {
            if error.code == "window_id_not_found" || error.code == "window_owner_pid_mismatch" {
                SnapshotStore.shared.invalidateWindowGeometry(pid: nil, windowId: windowId, includeWindow: true, includeZoom: true)
            }
            throw error
        }

        var degradedReasons: [String] = []

        // Check required TCC permissions before doing work. Without Screen Recording a tree read still works:
        // return the tree and say the screenshot is missing instead of failing the whole observation.
        let needAX = includeTree && !AXPermission.trusted
        var needScreen = includeScreenshot && !ScreenCapture.hasScreenRecordingPermission
        if needScreen && includeTree && !needAX {
            includeScreenshot = false
            needScreen = false
            degradedReasons.append("screen_recording_permission_missing")
        }
        if needAX || needScreen {
            var missing: [String] = []
            if needAX { missing.append("Accessibility") }
            if needScreen { missing.append("Screen Recording") }
            throw ToolError(
                "permission_denied",
                "\(missing.joined(separator: " and ")) permission required for NexComputer; grant access in System Settings -> Privacy & Security"
            )
        }

        // Resolve AXWindow if we need the tree (or to check minimized state when AX is trusted).
        var axWindow: AXNode? = nil
        if includeTree || AXPermission.trusted {
            let resolveTimeout = min(1.0, max(0.25, Float(timeoutMs) / 1000.0))
            axWindow = resolveAXWindow(pid: pid, windowId: windowId, windowInfo: windowInfo, timeoutSec: resolveTimeout)
            // A window that just appeared (launch_app, new document) is listed by the WindowServer before the
            // app publishes it to Accessibility. Give it up to ~1 s instead of returning an empty tree.
            if includeTree && axWindow == nil && AXPermission.trusted && !ScreenCapture.isScreenLocked() {
                let deadline = Date().addingTimeInterval(1.0)
                while axWindow == nil && Date() < deadline && !Task.isCancelled {
                    try? await Task.sleep(nanoseconds: 100_000_000)
                    guard WindowList.find(windowId: windowId) != nil else { break }
                    axWindow = resolveAXWindow(pid: pid, windowId: windowId, windowInfo: windowInfo, timeoutSec: resolveTimeout)
                }
            }
        }

        if includeTree && axWindow == nil {
            // While the session is locked Accessibility can list an app's windows but not resolve them.
            if ScreenCapture.isScreenLocked() {
                throw ToolError("screen_locked", "the Mac screen is locked; unlock the display before calling get_window_state")
            }
            degradedReasons.append("ax_window_unresolved")
        }

        if Task.isCancelled {
            throw ToolError("user_aborted", "get_window_state cancelled")
        }

        let isMinimized = axWindow?.bool(kAXMinimizedAttribute) ?? false

        // Capture screenshot if requested. Defer committing geometry to SnapshotStore until after the AX walk
        // completes and cancellation has been re-checked, so a cancelled observation publishes no state.
        var captured: CapturedImage? = nil
        if includeScreenshot {
            captured = try await ScreenCapture.captureWindow(
                windowInfo,
                isMinimized: isMinimized,
                maxDimension: maxImageDim
            )
            if Task.isCancelled {
                throw ToolError("user_aborted", "get_window_state cancelled")
            }
            if captured == nil {
                if ScreenCapture.isScreenLocked() {
                    throw ToolError("screen_locked", "the Mac screen is locked; unlock the display before capturing screenshots")
                }
                degradedReasons.append("px_capture_unavailable")
            }
        }

        let resolvedTitle: String = {
            if !windowInfo.title.isEmpty { return windowInfo.title }
            if let t = axWindow?.title, !t.isEmpty { return t }
            return ""
        }()

        let params = SnapshotParams(query: query, maxElements: maxElements, maxDepth: maxDepth)
        var walkResult: AXTreeWalkResult? = nil
        if includeTree, let axWindow {
            if Task.isCancelled {
                throw ToolError("user_aborted", "get_window_state cancelled")
            }
            walkResult = AXTreeWalker.walkLive(
                window: axWindow,
                pid: pid,
                maxElements: maxElements,
                maxDepth: maxDepth,
                query: query,
                timeoutMs: timeoutMs,
                isCancelled: { Task.isCancelled }
            )
        }

        if includeScreenshot && captured == nil {
            if Task.isCancelled || walkResult?.truncationReason == "cancelled" {
                throw ToolError("user_aborted", "get_window_state cancelled")
            }
            SnapshotStore.shared.invalidateWindowGeometry(pid: pid, windowId: windowId, includeWindow: true, includeZoom: true)
        }

        return try finalizeWindowObservation(
            windowInfo: windowInfo,
            resolvedTitle: resolvedTitle,
            includeTree: includeTree,
            axWindowResolved: axWindow != nil,
            params: params,
            since: since,
            query: query,
            treeFormat: treeFormat,
            captured: captured,
            walk: walkResult,
            initialDegradedReasons: degradedReasons
        )
    }

    // MARK: 3. get_desktop_state

    static let getDesktopState = ToolSpec(
        name: "get_desktop_state",
        description: "Capture a full-display screenshot and list on-screen windows. Registers desktop pixel geometry for desktop-scope coordinates.",
        inputSchema: Schema.object([
            "display_id": Schema.string("Display ID ('primary' or numeric CGDirectDisplayID). Defaults to main display."),
            "max_image_dimension": Schema.int("Long-edge pixel cap (0 = native resolution). Default 1280."),
            "max_dimension": Schema.int("Alias for max_image_dimension."),
            "include_windows": Schema.bool("Include on-screen windows list. Default true."),
        ]),
        isWrite: false
    ) { args in
        if Task.isCancelled {
            throw ToolError("user_aborted", "get_desktop_state cancelled")
        }
        let requestedDisplay = try resolveDisplayId(args)
        let maxDim = try resolveMaxDimension(args, defaultValue: ScreenCapture.defaultMaxDimension)
        let includeWindows = try args.bool("include_windows") ?? true

        let capture = try await ScreenCapture.captureDisplay(displayId: requestedDisplay, maxDimension: maxDim)
        if Task.isCancelled {
            throw ToolError("user_aborted", "get_desktop_state cancelled")
        }
        let screenshotId = SnapshotStore.shared.registerDesktopScreenshot(displayId: capture.displayId, geometry: capture.image.geometry)

        let selfPid = ProcessInfo.processInfo.processIdentifier
        let windows: [WindowInfo]
        if includeWindows {
            windows = WindowList.list(onScreenOnly: true).filter { w in
                w.pid != selfPid && w.bounds.intersects(capture.bounds)
            }
        } else {
            windows = []
        }

        let bx = TreeFormatter.safeRoundedInt(capture.bounds.minX)
        let by = TreeFormatter.safeRoundedInt(capture.bounds.minY)
        let bw = TreeFormatter.safeRoundedInt(capture.bounds.width)
        let bh = TreeFormatter.safeRoundedInt(capture.bounds.height)
        let header = "# Desktop display_id=\(capture.displayId) bounds=\(bx),\(by) \(bw)x\(bh)pt scale=\(capture.scaleFactor) screenshot=\(capture.image.width)x\(capture.image.height)px screenshot_id=\(screenshotId)"
        var lines = [header]
        if includeWindows {
            if windows.isEmpty {
                lines.append("(no on-screen windows)")
            } else {
                lines.append(contentsOf: windows.map { TreeFormatter.formatWindowLine($0) })
            }
        }

        let structured: JSONValue = [
            "screenshot_id": .string(screenshotId),
            "display": [
                "display_id": .int(Int(capture.displayId)),
                "bounds": .rect(capture.bounds),
                "scale_factor": .double(round4(capture.scaleFactor)),
            ],
            "screenshot": [
                "screenshot_id": .string(screenshotId),
                "width": .int(capture.image.width),
                "height": .int(capture.image.height),
                "scale_x": .double(round4(capture.image.geometry.scaleX)),
                "scale_y": .double(round4(capture.image.geometry.scaleY)),
            ],
            "windows": .array(windows.map(\.json)),
        ]
        let images = [ToolImage(mimeType: "image/jpeg", data: capture.image.jpeg)]
        return .ok(lines.joined(separator: "\n"), structured: structured, images: images)
    }

    // MARK: 4. zoom

    static let zoom = ToolSpec(
        name: "zoom",
        description: "Capture a native-resolution crop around (x1,y1)-(x2,y2) in a window screenshot's pixel coordinates, with 20% padding on each side (capped at 1600px long edge). Registers zoom geometry and returns `screenshot_id`.",
        inputSchema: Schema.object([
            "pid": Schema.int("Target process ID."),
            "window_id": Schema.int("Target window ID."),
            "target": Schema.anyObject("Alternative form: {kind:'window', pid, window_id}."),
            "screenshot_id": Schema.string("Optional screenshot_id from get_window_state to bind x1,y1,x2,y2 to that screenshot."),
            "x1": Schema.number("Left edge in screenshot pixels."),
            "y1": Schema.number("Top edge in screenshot pixels."),
            "x2": Schema.number("Right edge in screenshot pixels."),
            "y2": Schema.number("Bottom edge in screenshot pixels."),
        ]),
        isWrite: false
    ) { args in
        if Task.isCancelled {
            throw ToolError("user_aborted", "zoom cancelled")
        }
        let target = try TargetResolver.resolve(args, allowDesktop: false)
        guard case .window(let pid, let windowId) = target else {
            throw ToolError.invalid("zoom requires a window target (pid + window_id)")
        }

        let sourceScreenshotId: String?
        if args.has("screenshot_id") {
            let raw = try args.requireString("screenshot_id").trimmingCharacters(in: .whitespacesAndNewlines)
            guard !raw.isEmpty else {
                throw ToolError.invalid("screenshot_id must be a non-empty string; call get_window_state with include_screenshot:true again")
            }
            sourceScreenshotId = raw
        } else {
            sourceScreenshotId = nil
        }

        let x1: Double
        let y1: Double
        let x2: Double
        let y2: Double
        if args.has("x1") || args.has("y1") || args.has("x2") || args.has("y2") {
            x1 = try args.requireDouble("x1")
            y1 = try args.requireDouble("y1")
            x2 = try args.requireDouble("x2")
            y2 = try args.requireDouble("y2")
        } else if args.has("x") && args.has("y") && args.has("width") && args.has("height") {
            x1 = try args.requireDouble("x")
            y1 = try args.requireDouble("y")
            let w = try args.requireDouble("width")
            let h = try args.requireDouble("height")
            x2 = x1 + w
            y2 = y1 + h
        } else {
            throw ToolError.invalid("zoom requires x1, y1, x2, y2 in screenshot pixel coordinates")
        }

        let windowInfo = try WindowList.require(pid: pid, windowId: windowId)
        let pixelGeom: PixelGeometry
        if let sourceScreenshotId {
            guard let record = SnapshotStore.shared.screenshot(id: sourceScreenshotId) else {
                throw ToolError.invalid("screenshot_id '\(sourceScreenshotId)' is unknown or expired; call get_window_state with include_screenshot:true again")
            }
            guard Date().timeIntervalSince(record.createdAt) <= SnapshotStore.defaultWindowScreenshotMaxAge else {
                throw ToolError.invalid("screenshot_id '\(sourceScreenshotId)' has expired; call get_window_state with include_screenshot:true again")
            }
            guard case .window(let rPid, let rWid) = record.scope else {
                throw ToolError.invalid("screenshot_id '\(sourceScreenshotId)' is not a window screenshot; pass a screenshot_id from get_window_state")
            }
            guard rPid == pid && rWid == windowId else {
                throw ToolError.invalid("screenshot_id '\(sourceScreenshotId)' belongs to pid \(rPid) window \(rWid), not pid \(pid) window \(windowId); call get_window_state again")
            }
            let baseFrame = record.windowFrame ?? record.geometry.frame
            guard abs(baseFrame.width - windowInfo.bounds.width) <= 2.0,
                  abs(baseFrame.height - windowInfo.bounds.height) <= 2.0
            else {
                throw ToolError(
                    "no_screenshot_geometry",
                    "window size changed since screenshot '\(sourceScreenshotId)' for pid \(pid) window \(windowId); call get_window_state with include_screenshot:true first"
                )
            }
            pixelGeom = PixelGeometry(frame: windowInfo.bounds, imageSize: record.geometry.imageSize)
        } else {
            switch reconcileCachedGeometry(pid: pid, windowId: windowId, currentFrame: windowInfo.bounds) {
            case .valid(let g, _):
                pixelGeom = g
            case .resized:
                throw ToolError(
                    "no_screenshot_geometry",
                    "window size changed since the last screenshot for pid \(pid) window \(windowId); call get_window_state with include_screenshot:true first"
                )
            case .none:
                throw ToolError(
                    "no_screenshot_geometry",
                    "no screenshot geometry for pid \(pid) window \(windowId); call get_window_state with include_screenshot:true first"
                )
            }
        }

        if Task.isCancelled {
            throw ToolError("user_aborted", "zoom cancelled")
        }
        let isMinimized = AXPermission.trusted ? (resolveAXWindow(pid: pid, windowId: windowId, windowInfo: windowInfo)?.bool(kAXMinimizedAttribute) ?? false) : false
        let (captured, plan) = try await ScreenCapture.captureWindowZoom(
            windowInfo,
            pixelGeometry: pixelGeom,
            x1: x1, y1: y1, x2: x2, y2: y2,
            isMinimized: isMinimized
        )
        if Task.isCancelled {
            throw ToolError("user_aborted", "zoom cancelled")
        }
        let zoomScreenshotId = SnapshotStore.shared.registerZoomScreenshot(
            pid: pid,
            windowId: windowId,
            zoom: ZoomGeometry(geometry: captured.geometry, windowFrame: windowInfo.bounds)
        )

        let r = plan.paddedScreenshotRect
        let rx1 = TreeFormatter.safeRoundedInt(r.minX)
        let ry1 = TreeFormatter.safeRoundedInt(r.minY)
        let rx2 = TreeFormatter.safeRoundedInt(r.maxX)
        let ry2 = TreeFormatter.safeRoundedInt(r.maxY)
        let text = "zoom pid=\(pid) window_id=\(windowId) screenshot_id=\(zoomScreenshotId) region=\(rx1),\(ry1)-\(rx2),\(ry2)px -> \(captured.width)x\(captured.height)px (use screenshot_id or from_zoom:true)"
        let structured: JSONValue = [
            "pid": .int(Int(pid)),
            "window_id": .int(Int(windowId)),
            "screenshot_id": .string(zoomScreenshotId),
            "region_pixels": .rect(plan.paddedScreenshotRect),
            "region_global": .rect(plan.globalFrame),
            "screenshot": screenshotJSON(captured, screenshotId: zoomScreenshotId),
        ]
        return .ok(text, structured: structured, images: [ToolImage(mimeType: "image/jpeg", data: captured.jpeg)])
    }

    // MARK: 5. verify_state

    static let verifyState = ToolSpec(
        name: "verify_state",
        description: "Verify one or more deterministic predicates against a window's live accessibility state, with optional polling (`timeout_ms`) and final screenshot.",
        inputSchema: Schema.object([
            "pid": Schema.int("Target process ID."),
            "window_id": Schema.int("Target window ID."),
            "target": Schema.anyObject("Alternative form: {kind:'window', pid, window_id}."),
            "expect": Schema.array("Non-empty list of predicate objects (element_token checks, text_present, text_absent, window_title_contains, focused_role)."),
            "timeout_ms": Schema.int("Wait budget in ms; 0 checks once (default), >0 polls every 150ms until all predicates are satisfied or timeout."),
            "include_screenshot": Schema.bool("Attach a final JPEG screenshot of the window. Default false."),
        ], required: ["expect"]),
        isWrite: false
    ) { args in
        let target = try TargetResolver.resolve(args, allowDesktop: false)
        guard case .window(let pid, let windowId) = target else {
            throw ToolError.invalid("verify_state requires a window target (pid + window_id)")
        }
        guard let rawExpect = try args.array("expect"), !rawExpect.isEmpty else {
            throw ToolError.invalid("`expect` must be a non-empty array of predicate objects")
        }
        let timeoutMs = try args.int("timeout_ms") ?? 0
        guard timeoutMs >= 0, timeoutMs <= 120_000 else {
            throw ToolError.invalid("timeout_ms must be between 0 and 120000")
        }
        let includeScreenshot = try args.bool("include_screenshot") ?? false

        // Parse predicates first so bad syntax fails fast.
        var parsed: [(predicate: StatePredicate, raw: JSONValue, summary: String)] = []
        parsed.reserveCapacity(rawExpect.count)
        for (i, raw) in rawExpect.enumerated() {
            let (pred, summary) = try StateVerifier.parsePredicate(raw, at: i)
            parsed.append((pred, raw, summary))
        }

        let windowInfo = try WindowList.require(pid: pid, windowId: windowId)

        // Check permissions needed.
        let needsAX = parsed.contains { item in
            switch item.predicate {
            case .windowTitleContains: return false
            default: return true
            }
        }
        if needsAX && !AXPermission.trusted {
            throw ToolError(
                "permission_denied",
                "Accessibility permission is required for verify_state; grant access to NexComputer in System Settings -> Privacy & Security -> Accessibility"
            )
        }
        if includeScreenshot && !ScreenCapture.hasScreenRecordingPermission {
            throw ToolError(
                "permission_denied",
                "Screen Recording permission is required when include_screenshot:true; grant access in System Settings -> Privacy & Security -> Screen Recording"
            )
        }

        // Resolve all element_tokens upfront (throws invalid_element_token / unknown_snapshot / stale_snapshot / element_not_found).
        // Also pre-redact expected value predicates targeting snapshot-known secure fields so secrets never leak
        // even when AX reads fail or time out.
        var resolvedElements: [String: ElementRef] = [:]
        var initialSecureTokens: Set<String> = []
        for i in parsed.indices {
            if case .element(let token, let assertion) = parsed[i].predicate {
                let (snap, el) = try SnapshotStore.shared.resolve(token: token)
                guard snap.pid == pid && snap.windowId == windowId else {
                    throw ToolError.invalid("element_token \(token) belongs to pid \(snap.pid) window \(snap.windowId), not pid \(pid) window \(windowId)")
                }
                resolvedElements[token] = el
                if el.isSecureField {
                    initialSecureTokens.insert(token)
                    switch assertion {
                    case .valueEquals, .valueContains:
                        let redacted = StateVerifier.redactPredicate(raw: parsed[i].raw, token: token, assertion: assertion)
                        parsed[i].raw = redacted.raw
                        parsed[i].summary = redacted.summary
                    case .exists, .enabled, .focused, .selected:
                        break
                    }
                }
            }
        }

        if Task.isCancelled {
            throw ToolError("user_aborted", "verify_state cancelled")
        }

        let startNs = DispatchTime.now().uptimeNanoseconds
        let deadlineNs: UInt64? = (timeoutMs > 0) ? (startNs &+ UInt64(timeoutMs) * 1_000_000) : nil

        let needsTextWalk = parsed.contains { item in
            switch item.predicate {
            case .textPresent, .textAbsent: return true
            default: return false
            }
        }
        if needsTextWalk {
            AXSafeReader.enableManualAccessibility(
                pid: pid,
                deadlineNs: deadlineNs,
                maxTimeoutSec: 0.25,
                isCancelled: { Task.isCancelled }
            )
        }

        let evaluation = try await StateVerifier.evaluatePolling(
            parsed,
            initialSecureTokens: initialSecureTokens,
            timeoutMs: timeoutMs,
            pollIntervalNs: 150_000_000,
            makeSource: { activeDeadline in
                LiveVerifyStateSource(
                    pid: pid,
                    windowId: windowId,
                    windowInfo: windowInfo,
                    resolvedElements: resolvedElements,
                    deadlineNs: activeDeadline,
                    maxCallTimeoutSec: 0.25,
                    isCancelled: { Task.isCancelled },
                    enableManualAccessibilityOnWalk: false
                )
            }
        )

        if Task.isCancelled {
            throw ToolError("user_aborted", "verify_state cancelled")
        }

        var captured: CapturedImage? = nil
        var screenshotId: String? = nil
        if includeScreenshot {
            let isMinimized = AXPermission.trusted ? (resolveAXWindow(pid: pid, windowId: windowId, windowInfo: windowInfo)?.bool(kAXMinimizedAttribute) ?? false) : false
            captured = try await ScreenCapture.captureWindow(windowInfo, isMinimized: isMinimized)
            if Task.isCancelled {
                throw ToolError("user_aborted", "verify_state cancelled")
            }
            if let captured {
                screenshotId = recordCapturedGeometry(pid: pid, windowId: windowId, geometry: captured.geometry)
            }
        }

        let text = StateVerifier.formatText(satisfied: evaluation.satisfied, results: evaluation.results)
        var structured: [String: JSONValue] = [
            "satisfied": .bool(evaluation.satisfied),
            "results": .array(evaluation.results.map(\.json)),
        ]
        if includeScreenshot {
            structured["screenshot"] = screenshotJSON(captured, screenshotId: screenshotId)
            if let screenshotId {
                structured["screenshot_id"] = .string(screenshotId)
            }
        }
        let images = captured.map { [ToolImage(mimeType: "image/jpeg", data: $0.jpeg)] } ?? []
        return .ok(text, structured: .object(structured), images: images)
    }
}
