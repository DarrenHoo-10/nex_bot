import Foundation

/// A ranked list (recent activity, search hits or attention) with the paths to
/// its visible parents. A descendant raises its entire branch in the ranking.
public struct CliSessionOutline: Identifiable, Equatable, Sendable {
    public let id: CliSessionKey
    public let rootKey: CliSessionKey
    public let depth: Int
    public let childCount: Int
    /// Visible ancestor rails that continue below this row, capped at phone width.
    public let guides: [Int]

    public init(id: CliSessionKey, rootKey: CliSessionKey? = nil, depth: Int = 0, childCount: Int = 0, guides: [Int] = []) {
        self.id = id
        self.rootKey = rootKey ?? id
        self.depth = depth
        self.childCount = childCount
        self.guides = guides
    }

    /// A ranked hit needs an unbroken eligible path to a root. Invalid paths
    /// are discarded as a unit, even when the hit is selected or waiting.
    public static func rows(
        ranked: [CliSessionKey],
        eligible: Set<CliSessionKey>,
        parent: (CliSessionKey) -> CliSessionKey?,
        closed: (CliSessionKey) -> Bool,
        orderRoots: (([CliSessionKey]) -> [CliSessionKey])? = nil,
        orderChildren: (([CliSessionKey]) -> [CliSessionKey])? = nil
    ) -> [Self] {
        var roots: [CliSessionKey] = []
        var children: [CliSessionKey: [CliSessionKey]] = [:]
        var added = Set<CliSessionKey>()
        for key in ranked where !added.contains(key) {
            var path: [CliSessionKey] = []
            var cursor: CliSessionKey? = key
            var visiting = Set<CliSessionKey>()
            while let node = cursor, eligible.contains(node), !added.contains(node), visiting.insert(node).inserted {
                path.append(node)
                cursor = parent(node)
            }
            if let cursor, !added.contains(cursor) { continue }
            var anchor = cursor
            for node in path.reversed() {
                if let anchor { children[anchor, default: []].append(node) }
                else { roots.append(node) }
                added.insert(node)
                anchor = node
            }
        }
        var rows: [Self] = []
        let sortedRoots = orderRoots?(roots) ?? roots
        var stack = sortedRoots.reversed().map { ($0, $0, 0, [Int]()) }
        while let (node, root, depth, guides) = stack.popLast() {
            let rawKids = children[node] ?? []
            let kids = rawKids.count > 1 ? (orderChildren?(rawKids) ?? rawKids) : rawKids
            rows.append(Self(id: node, rootKey: root, depth: depth, childCount: kids.count, guides: guides))
            if !kids.isEmpty && !closed(node) {
                for child in kids.reversed() {
                    let level = min(depth + 1, 4)
                    let extend = child != kids.last && !guides.contains(level)
                    stack.append((child, root, depth + 1, extend ? guides + [level] : guides))
                }
            }
        }
        return rows
    }
}

/// In-process drag token for reordering sibling sessions within one project folder.
public struct CliSessionReorderDrag: Equatable, Codable, Sendable {
    public static let typeIdentifier = "cn.nexorai.nexbot.session-reorder"

    public let token: UUID
    public let deviceId: String
    public let folderNodeId: String
    public let parent: CliSessionKey?
    public let key: CliSessionKey

    public init(
        token: UUID = UUID(),
        deviceId: String,
        folderNodeId: String,
        parent: CliSessionKey?,
        key: CliSessionKey
    ) {
        self.token = token
        self.deviceId = deviceId
        self.folderNodeId = folderNodeId
        self.parent = parent
        self.key = key
    }

    /// True only when this drag targets a distinct sibling inside the same device/folder/parent scope
    /// and the incoming drop item actually advertises our dedicated reorder type.
    public func canDrop(
        onto targetKey: CliSessionKey,
        deviceId: String,
        folderNodeId: String,
        parent: CliSessionKey?,
        hasReorderItem: Bool
    ) -> Bool {
        hasReorderItem
            && self.deviceId == deviceId
            && self.folderNodeId == folderNodeId
            && self.parent == parent
            && self.key != targetKey
    }

    /// Verifies a dropped provider payload against the active drag token and target scope.
    public static func verifiedDrop(
        data: Data?,
        active: Self?,
        targetKey: CliSessionKey,
        deviceId: String,
        folderNodeId: String,
        parent: CliSessionKey?
    ) -> Self? {
        guard let data,
              let active,
              let decoded = try? JSONDecoder().decode(Self.self, from: data),
              decoded == active,
              decoded.canDrop(
                  onto: targetKey,
                  deviceId: deviceId,
                  folderNodeId: folderNodeId,
                  parent: parent,
                  hasReorderItem: true
              ) else {
            return nil
        }
        return decoded
    }
}
