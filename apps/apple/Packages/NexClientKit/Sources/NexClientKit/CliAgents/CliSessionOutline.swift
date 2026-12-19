/// A ranked list (recent activity, search hits or attention) with the paths to
/// its visible parents. A descendant raises its entire branch in the ranking.
public struct CliSessionOutline: Identifiable, Equatable, Sendable {
    public let id: CliSessionKey
    public let depth: Int
    public let childCount: Int
    /// Visible ancestor rails that continue below this row, capped at phone width.
    public let guides: [Int]

    /// Only follow links within the caller's eligible set. Hidden or missing
    /// parents leave a root, and a malformed cycle cannot lose an entire family.
    /// Optional `orderChildren` fixes sibling order inside each parent while keeping root branches ranked by `ranked`.
    public static func rows(
        ranked: [CliSessionKey],
        eligible: Set<CliSessionKey>,
        parent: (CliSessionKey) -> CliSessionKey?,
        closed: (CliSessionKey) -> Bool,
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
            var anchor = cursor.flatMap { added.contains($0) ? $0 : nil }
            for node in path.reversed() {
                if let anchor { children[anchor, default: []].append(node) }
                else { roots.append(node) }
                added.insert(node)
                anchor = node
            }
        }
        var rows: [Self] = []
        var stack = roots.reversed().map { ($0, 0, [Int]()) }
        while let (node, depth, guides) = stack.popLast() {
            let rawKids = children[node] ?? []
            let kids = rawKids.count > 1 ? (orderChildren?(rawKids) ?? rawKids) : rawKids
            rows.append(Self(id: node, depth: depth, childCount: kids.count, guides: guides))
            if !kids.isEmpty && !closed(node) {
                for child in kids.reversed() {
                    let level = min(depth + 1, 4)
                    let extend = child != kids.last && !guides.contains(level)
                    stack.append((child, depth + 1, extend ? guides + [level] : guides))
                }
            }
        }
        return rows
    }
}
