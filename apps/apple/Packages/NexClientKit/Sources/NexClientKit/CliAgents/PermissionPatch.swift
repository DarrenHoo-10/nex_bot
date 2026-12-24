import Foundation

/// Approval-only accounting. The transcript parser intentionally omits
/// metadata-only files, so match each source operation to its own preview.
struct PermissionPatch {
    var files: [DiffFile] = []
    var operations: [String] = []

    init?(_ patch: String) {
        let lines = patch.replacingOccurrences(of: "\r\n", with: "\n").components(separatedBy: "\n")
        let codex = lines.contains("*** Begin Patch")
        let git = lines.contains { $0.hasPrefix("diff --git ") }
        let starts = lines.indices.filter { index in
            let line = lines[index]
            if codex { return line.hasPrefix("*** ") && !["*** Begin Patch", "*** End Patch", "*** End of File"].contains(line) && !line.hasPrefix("*** Move to: ") }
            if git { return line.hasPrefix("diff --git ") }
            return line.hasPrefix("--- ") && index + 1 < lines.count && lines[index + 1].hasPrefix("+++ ")
        }
        guard let first = starts.first, lines[..<first].allSatisfy({ $0.isEmpty || $0 == "*** Begin Patch" }),
              !codex || lines.last(where: { !$0.isEmpty }) == "*** End Patch" else { return nil }
        for (start, end) in zip(starts, starts.dropFirst() + [lines.count]) {
            let block = lines[start..<end]
            let header = lines[start]
            let before = operations.count
            if codex {
                guard let prefix = ["*** Update File: ", "*** Add File: ", "*** Delete File: "].first(where: header.hasPrefix) else { return nil }
                let path = String(header.dropFirst(prefix.count))
                guard !path.isEmpty else { return nil }
                let moves = block.filter { $0.hasPrefix("*** Move to: ") }
                guard moves.count <= 1 else { return nil }
                if let move = moves.first {
                    let target = String(move.dropFirst("*** Move to: ".count))
                    guard prefix == "*** Update File: ", !target.isEmpty else { return nil }
                    operations.append("移动 \(path) → \(target)")
                }
                if prefix == "*** Delete File: " { operations.append("删除 " + path) }
                if prefix == "*** Add File: " { operations.append("新增 " + path) }
            } else {
                func fields(_ prefix: String) -> [String] {
                    block.filter { $0.hasPrefix(prefix) }.map { String($0.dropFirst(prefix.count)) }
                }
                let from = fields("rename from "), to = fields("rename to ")
                guard from.count == to.count, from.count <= 1 else { return nil }
                if let old = from.first, let new = to.first { operations.append("移动 \(old) → \(new)") }
                if block.contains("+++ /dev/null") || !fields("deleted file mode ").isEmpty {
                    let path = fields("--- ").first ?? fields("diff --git ").first?.components(separatedBy: " b/").first
                    guard let path, !path.isEmpty else { return nil }
                    operations.append("删除 " + (path.hasPrefix("a/") ? String(path.dropFirst(2)) : path))
                }
            }
            let parsed = TextDiff.parsePatch(block.joined(separator: "\n"))
            let data = block.dropFirst().filter { line in
                (line.hasPrefix("+") || line.hasPrefix("-")) && (codex || (!line.hasPrefix("--- ") && !line.hasPrefix("+++ ")))
            }
            guard parsed.count <= 1, operations.count > before || !parsed.isEmpty,
                  parsed.reduce(0, { $0 + $1.added + $1.removed }) == data.count else { return nil }
            for line in block.dropFirst() where !line.isEmpty {
                guard ["+", "-", " ", "@@", "*** Move to: ", "*** End Patch", "*** End of File",
                       "index ", "rename from ", "rename to ", "similarity index ", "deleted file mode ",
                       "new file mode ", "\\ No newline"].contains(where: line.hasPrefix) else { return nil }
            }
            files += parsed
        }
    }
}
