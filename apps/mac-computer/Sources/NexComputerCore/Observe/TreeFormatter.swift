import CoreGraphics
import Foundation

/// How a `since` request resolved against stored snapshots.
public enum SinceResolution: Equatable {
    case diff(base: WindowSnapshot)
    case full(reason: String) // "full:unknown_snapshot", "full:other_window", "full:params_changed"

    public var statusString: String {
        switch self {
        case .diff: return "diff"
        case .full(let reason): return reason
        }
    }

    public static func == (lhs: SinceResolution, rhs: SinceResolution) -> Bool {
        switch (lhs, rhs) {
        case (.diff(let a), .diff(let b)): return a.id == b.id
        case (.full(let a), .full(let b)): return a == b
        default: return false
        }
    }
}

/// Diff between two snapshots of the same window with matching walk parameters.
public struct SnapshotDiffResult {
    public var baseId: String
    public var added: [ElementRef]
    public var changed: [ElementRef]
    public var removed: [ElementRef]
    /// Elements absent from `current` whose ancestor subtree had an AX read error; NOT reported as deterministic removals.
    public var unverifiedRemoved: [ElementRef]
    public var reindexed: [(oldIndex: Int, newIndex: Int)]
    public var focusedElement: ElementRef?

    public init(
        baseId: String,
        added: [ElementRef],
        changed: [ElementRef],
        removed: [ElementRef],
        unverifiedRemoved: [ElementRef] = [],
        reindexed: [(oldIndex: Int, newIndex: Int)],
        focusedElement: ElementRef?
    ) {
        self.baseId = baseId
        self.added = added
        self.changed = changed
        self.removed = removed
        self.unverifiedRemoved = unverifiedRemoved
        self.reindexed = reindexed
        self.focusedElement = focusedElement
    }

    public var hasChanges: Bool {
        !added.isEmpty || !changed.isEmpty || !removed.isEmpty || !reindexed.isEmpty
    }
}

public enum SnapshotDiff {
    /// Maximum number of reindexed entries kept inline in a `since` diff before falling back to a full tree.
    public static let maxInlineReindexed = 20

    /// Returns true when too many elements were reindexed or changed for a diff to remain concise and safe.
    public static func shouldFallbackToFull(_ diff: SnapshotDiffResult, currentElementCount: Int) -> Bool {
        if diff.reindexed.count > maxInlineReindexed {
            return true
        }
        let changeLines = diff.added.count + diff.changed.count + diff.removed.count
        if currentElementCount > maxInlineReindexed && changeLines >= currentElementCount {
            return true
        }
        return false
    }
    /// Resolves `since` (`"latest"` or a snapshot id) against `store` BEFORE the new snapshot is registered.
    public static func resolveSince(
        _ since: String,
        pid: pid_t,
        windowId: CGWindowID,
        params: SnapshotParams,
        store: SnapshotStore = .shared
    ) -> SinceResolution {
        let trimmed = since.trimmingCharacters(in: .whitespacesAndNewlines)
        let base: WindowSnapshot?
        if trimmed.lowercased() == "latest" {
            base = store.latest(pid: pid, windowId: windowId)
        } else {
            base = store.snapshot(id: trimmed.lowercased())
        }
        guard let base else {
            return .full(reason: "full:unknown_snapshot")
        }
        guard base.pid == pid && base.windowId == windowId else {
            return .full(reason: "full:other_window")
        }
        guard base.params == params else {
            return .full(reason: "full:params_changed")
        }
        guard !base.isPartial else {
            return .full(reason: "full:partial_snapshot")
        }
        return .diff(base: base)
    }

    /// Frame difference check with 1pt tolerance to filter subpixel jitter.
    public static func frameChanged(_ a: CGRect?, _ b: CGRect?) -> Bool {
        switch (a, b) {
        case (nil, nil): return false
        case (nil, _), (_, nil): return true
        case (let r1?, let r2?):
            return abs(r1.minX - r2.minX) > 1.0
                || abs(r1.minY - r2.minY) > 1.0
                || abs(r1.width - r2.width) > 1.0
                || abs(r1.height - r2.height) > 1.0
        }
    }

    /// True if any observable state field changed between two matched elements.
    public static func elementChanged(_ old: ElementRef, _ new: ElementRef) -> Bool {
        if old.value != new.value { return true }
        if old.enabled != new.enabled { return true }
        if old.focused != new.focused { return true }
        if old.selected != new.selected { return true }
        if frameChanged(old.frame, new.frame) { return true }
        return false
    }

    /// Computes added, changed, removed, and reindexed elements between `base` and `current` by `signature`.
    public static func compute(base: WindowSnapshot, current: WindowSnapshot) -> SnapshotDiffResult {
        var oldBySig: [String: ElementRef] = [:]
        oldBySig.reserveCapacity(base.elements.count)
        for el in base.elements where oldBySig[el.signature] == nil {
            oldBySig[el.signature] = el
        }

        var newBySig: [String: ElementRef] = [:]
        newBySig.reserveCapacity(current.elements.count)
        for el in current.elements where newBySig[el.signature] == nil {
            newBySig[el.signature] = el
        }

        var added: [ElementRef] = []
        var changed: [ElementRef] = []
        var reindexed: [(Int, Int)] = []

        for el in current.elements {
            guard let old = oldBySig[el.signature] else {
                added.append(el)
                continue
            }
            if elementChanged(old, el) {
                changed.append(el)
            } else if old.index != el.index {
                reindexed.append((old.index, el.index))
            }
        }

        let unreadablePrefixes = current.incompleteSubtreeSignatures
        func isUnderUnreadableSubtree(_ sig: String) -> Bool {
            for prefix in unreadablePrefixes {
                if sig == prefix || sig.hasPrefix(prefix + "/") {
                    return true
                }
            }
            return false
        }

        var removed: [ElementRef] = []
        var unverifiedRemoved: [ElementRef] = []
        for old in base.elements where newBySig[old.signature] == nil {
            if isUnderUnreadableSubtree(old.signature) {
                unverifiedRemoved.append(old)
            } else {
                removed.append(old)
            }
        }

        // Prefer the deepest focused element (e.g. a focused text field rather than the window container).
        let focused = current.elements.last(where: { $0.focused })

        return SnapshotDiffResult(
            baseId: base.id,
            added: added,
            changed: changed,
            removed: removed,
            unverifiedRemoved: unverifiedRemoved,
            reindexed: reindexed,
            focusedElement: focused
        )
    }
}

public enum TreeFormatter {
    public static let maxInlineValueLength = 80

    /// Sanitizes control/newline characters into single spaces so every tree row stays on one line.
    public static func sanitizeInline(_ s: String) -> String {
        var out = ""
        out.reserveCapacity(s.count)
        for ch in s {
            if ch == "\n" || ch == "\r" || ch == "\t" {
                out.append(" ")
            } else {
                out.append(ch)
            }
        }
        return out
    }

    public static func quote(_ s: String) -> String {
        let escaped = sanitizeInline(s)
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\"", with: "\\\"")
        return "\"\(escaped)\""
    }

    /// Truncates a value string to `maxInlineValueLength` (80) characters, appending `…` when cut.
    public static func truncateValue(_ s: String, limit: Int = maxInlineValueLength) -> String {
        let clean = sanitizeInline(s)
        guard clean.count > limit else { return clean }
        let keep = max(1, limit - 1)
        return String(clean.prefix(keep)) + "…"
    }

    /// Safely rounds a `CGFloat` to `Int` without trapping on NaN, infinity, or out-of-range magnitudes.
    public static func safeRoundedInt(_ v: CGFloat) -> Int {
        let d = Double(v)
        guard d.isFinite else { return 0 }
        let rounded = d.rounded()
        if let exact = Int(exactly: rounded) {
            return exact
        }
        return rounded > 0 ? Int.max : Int.min
    }

    /// Formats the body of an element row: `[N] AXRole "Label" id=... value=... focused selected disabled @x,y wxh`.
    public static func formatElementBody(
        _ el: ElementRef,
        geometry: PixelGeometry?,
        includeFrame: Bool = true
    ) -> String {
        var parts: [String] = ["[\(el.index)]", el.role]

        if !el.label.isEmpty {
            parts.append(quote(el.label))
        }

        // Show meaningful accessibility identifiers (skip AppKit's internal `_NS:` auto-ids).
        if !el.identifier.isEmpty,
           !el.identifier.hasPrefix("_NS:"),
           el.identifier != el.label
        {
            parts.append("id=\(sanitizeInline(el.identifier))")
        }

        if el.isSecureField {
            parts.append("value=<redacted>")
        } else if let v = el.value, !v.isEmpty {
            if (el.role == "AXCheckBox" || el.role == "AXRadioButton") && (v == "0" || v == "1" || v == "2") {
                parts.append("value=\(v)")
            } else {
                parts.append("value=\(quote(truncateValue(v)))")
            }
        }

        if el.focused { parts.append("focused") }
        if el.selected { parts.append("selected") }
        if !el.enabled { parts.append("disabled") }

        if includeFrame, let f = el.frame,
           f.minX.isFinite, f.minY.isFinite, f.width.isFinite, f.height.isFinite,
           f.width > 0, f.height > 0
        {
            let r = geometry.map { $0.toPixel(f) } ?? f
            if r.minX.isFinite, r.minY.isFinite, r.width.isFinite, r.height.isFinite {
                let x = safeRoundedInt(r.minX)
                let y = safeRoundedInt(r.minY)
                let w = safeRoundedInt(r.width)
                let h = safeRoundedInt(r.height)
                parts.append("@\(x),\(y) \(w)x\(h)")
            }
        }

        return parts.joined(separator: " ")
    }

    /// Formats one indented Markdown bullet row.
    public static func formatRow(_ el: ElementRef, geometry: PixelGeometry?) -> String {
        let indent = String(repeating: "  ", count: max(0, el.depth))
        let includeFrame = !(el.depth == 0 && el.role == "AXWindow")
        return "\(indent)- \(formatElementBody(el, geometry: geometry, includeFrame: includeFrame))"
    }

    /// Formats the two-line header of `get_window_state`.
    public static func formatHeader(
        appName: String,
        windowTitle: String,
        pid: pid_t,
        windowId: CGWindowID,
        snapshotId: String?,
        elementCount: Int,
        truncated: Bool,
        truncationReason: String?,
        screenshot: CapturedImage?,
        screenshotId: String? = nil,
        coordinateGeometry: PixelGeometry?,
        geometryResized: Bool = false,
        degradedReason: String?,
        sinceStatus: String?,
        query: String?,
        partial: Bool = false,
        treeIncluded: Bool = true,
        snapshotPreserved: Bool = true
    ) -> String {
        let titlePart = windowTitle.isEmpty ? "(untitled)" : sanitizeInline(windowTitle)
        let line1 = "# \(sanitizeInline(appName)) — \(titlePart)  pid=\(pid) window_id=\(windowId)"

        var meta: [String] = []
        if let snapshotId {
            meta.append("snapshot_id=\(snapshotId)")
            meta.append("elements=\(elementCount)")
            if truncated, let reason = truncationReason {
                meta.append("truncated=true(\(reason))")
            } else {
                meta.append("truncated=\(truncated)")
            }
            if partial {
                meta.append("partial=true")
            }
        } else if treeIncluded && partial {
            meta.append(snapshotPreserved ? "snapshot=preserved" : "snapshot=none")
            meta.append("elements=\(elementCount)")
            if truncated, let reason = truncationReason {
                meta.append("truncated=true(\(reason))")
            } else {
                meta.append("truncated=\(truncated)")
            }
            meta.append("partial=true")
        } else {
            meta.append("tree=skipped")
        }

        if let shot = screenshot {
            let scaleStr = String(format: "%.2f", shot.geometry.scaleX)
            var shotMeta = "screenshot=\(shot.width)x\(shot.height)px (\(scaleStr) px/pt)"
            if let screenshotId {
                shotMeta += " screenshot_id=\(screenshotId)"
            }
            meta.append(shotMeta)
        } else if let geom = coordinateGeometry {
            let scaleStr = String(format: "%.2f", geom.scaleX)
            meta.append("screenshot=none coords=pixels (\(scaleStr) px/pt)")
        } else if geometryResized {
            meta.append("screenshot=none coords=points (window_resized: recapture with include_screenshot:true)")
        } else {
            meta.append("screenshot=none coords=points")
        }

        if let sinceStatus { meta.append("since=\(sinceStatus)") }
        if let query, !query.isEmpty { meta.append("query=\(quote(query))") }
        if let degradedReason { meta.append("degraded=\(degradedReason)") }

        return "\(line1)\n\(meta.joined(separator: " "))"
    }

    /// Formats a full tree body (all rows).
    public static func formatTree(_ elements: [ElementRef], geometry: PixelGeometry?) -> String {
        guard !elements.isEmpty else { return "(no elements)" }
        return elements.map { formatRow($0, geometry: geometry) }.joined(separator: "\n")
    }

    /// Formats a `since` diff body.
    public static func formatDiff(_ diff: SnapshotDiffResult, geometry: PixelGeometry?) -> String {
        if !diff.hasChanges && diff.unverifiedRemoved.isEmpty {
            if let focused = diff.focusedElement {
                return "no change since \(diff.baseId); focused: \(formatElementBody(focused, geometry: geometry))"
            }
            return "no change since \(diff.baseId)"
        }
        var lines: [String] = []
        for el in diff.added {
            lines.append("+ \(formatElementBody(el, geometry: geometry))")
        }
        for el in diff.changed {
            lines.append("~ \(formatElementBody(el, geometry: geometry))")
        }
        for old in diff.removed {
            lines.append("- \(formatElementBody(old, geometry: geometry))")
        }
        if !diff.reindexed.isEmpty {
            let mapping = diff.reindexed.map { "\($0.oldIndex)->\($0.newIndex)" }.joined(separator: ", ")
            lines.append("reindexed: \(mapping)")
        }
        if !diff.unverifiedRemoved.isEmpty {
            lines.append("unreadable: \(diff.unverifiedRemoved.count) element(s) under unreadable subtrees omitted from removals")
        }
        return lines.joined(separator: "\n")
    }

    /// Builds the `structured.elements` array for `tree_format:"elements"` or `"both"`.
    public static func elementsJSON(
        _ elements: [ElementRef],
        snapshotId: String,
        geometry: PixelGeometry?
    ) -> JSONValue {
        elementsJSON(elements, optionalSnapshotId: snapshotId, geometry: geometry)
    }

    /// Builds `structured.elements` when a partial read was not registered as a new snapshot (`optionalSnapshotId == nil`).
    public static func elementsJSON(
        _ elements: [ElementRef],
        optionalSnapshotId snapshotId: String?,
        geometry: PixelGeometry?
    ) -> JSONValue {
        .array(elements.map { el in
            var obj: [String: JSONValue] = [
                "element_index": .int(el.index),
                "element_token": snapshotId.map { .string("\($0):\(el.index)") } ?? .null,
                "role": .string(el.role),
                "label": .string(el.label),
                "value": el.isSecureField ? .string("<redacted>") : .from(el.value),
                "frame": el.frame.map { f in JSONValue.rect(geometry.map { $0.toPixel(f) } ?? f) } ?? .null,
                "enabled": .bool(el.enabled),
                "focused": .bool(el.focused),
                "selected": .bool(el.selected),
                "actions": .array(el.actions.map { .string($0) }),
                "depth": .int(el.depth),
                "parent_index": .from(el.parentIndex),
            ]
            if !el.identifier.isEmpty {
                obj["identifier"] = .string(el.identifier)
            }
            return .object(obj)
        })
    }

    /// Formats one line of `list_windows` or `get_desktop_state`.
    public static func formatWindowLine(_ w: WindowInfo, isMinimized: Bool? = nil) -> String {
        let x = safeRoundedInt(w.bounds.minX)
        let y = safeRoundedInt(w.bounds.minY)
        let width = safeRoundedInt(w.bounds.width)
        let height = safeRoundedInt(w.bounds.height)
        var status = w.isOnScreen ? "on-screen" : "off-screen"
        if isMinimized == true && !w.isOnScreen {
            status += " minimized"
        }
        return "\(w.pid) \(w.windowId) \(sanitizeInline(w.appName)) \(quote(w.title)) \(x),\(y) \(width)x\(height) [\(status)]"
    }
}
