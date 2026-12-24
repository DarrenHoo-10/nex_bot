import Foundation

public enum PermissionFileOperation: Sendable {
    case delete(String), add(String, executable: Bool = false), move(String, String), modify(String)

    var path: String {
        switch self {
        case .delete(let path), .add(let path, _), .move(let path, _), .modify(let path): path
        }
    }

    public var isDeletion: Bool {
        if case .delete = self { return true }
        return false
    }

    public var label: String {
        switch self {
        case .delete: "删除 " + path
        case .add(_, let executable): "新增 " + path + (executable ? "（可执行）" : "")
        case .move(_, let target): "移动 \(path) → \(target)"
        case .modify: "修改 " + path
        }
    }
}

/// Approval-only accounting. The transcript parser intentionally omits
/// metadata-only files, so match each source operation to its own preview.
struct PermissionPatch {
    var files: [DiffFile] = []
    var operations: [PermissionFileOperation] = []
    var paths: Set<String> = []

    init?(_ patch: String) {
        let lines = patch.replacingOccurrences(of: "\r\n", with: "\n").components(separatedBy: "\n")
        if lines.first(where: { !$0.isEmpty }) == "*** Begin Patch" {
            guard readCodex(lines) else { return nil }
        } else {
            guard readUnified(lines) else { return nil }
        }
    }

    private mutating func readCodex(_ lines: [String]) -> Bool {
        let starts = lines.indices.filter {
            let line = lines[$0]
            return line.hasPrefix("*** ") && !["*** Begin Patch", "*** End Patch", "*** End of File"].contains(line)
                && !line.hasPrefix("*** Move to: ")
        }
        guard let first = starts.first, lines[..<first].filter({ !$0.isEmpty }) == ["*** Begin Patch"],
              lines.last(where: { !$0.isEmpty }) == "*** End Patch" else { return false }
        for (start, end) in zip(starts, starts.dropFirst() + [lines.count]) {
            let header = lines[start]
            let block = lines[start..<end]
            guard let prefix = ["*** Update File: ", "*** Add File: ", "*** Delete File: "].first(where: header.hasPrefix) else { return false }
            let path = String(header.dropFirst(prefix.count))
            guard !path.isEmpty else { return false }
            let moves = block.filter { $0.hasPrefix("*** Move to: ") }
            guard moves.count <= 1 else { return false }
            let before = operations.count
            if let move = moves.first {
                let target = String(move.dropFirst("*** Move to: ".count))
                guard prefix == "*** Update File: ", !target.isEmpty else { return false }
                operations.append(.move(path, target))
            }
            if prefix == "*** Delete File: " { operations.append(.delete(path)) }
            if prefix == "*** Add File: " { operations.append(.add(path)) }
            let parsed = TextDiff.parsePatch(block.joined(separator: "\n"))
            let data = block.dropFirst().filter { $0.hasPrefix("+") || $0.hasPrefix("-") }
            guard parsed.count <= 1, operations.count > before || !parsed.isEmpty,
                  parsed.reduce(0, { $0 + $1.added + $1.removed }) == data.count else { return false }
            for line in block.dropFirst() where !line.isEmpty {
                guard ["+", "-", " ", "@@", "*** Move to: ", "*** End Patch", "*** End of File"].contains(where: line.hasPrefix) else { return false }
            }
            paths.insert(path)
            files += parsed
        }
        return true
    }

    // Read a counted hunk before looking for another file header. In particular
    // "--- count;" and "+++ count;" are ordinary deleted and inserted lines.
    private static func hunk(_ lines: [String], at index: inout Int, file: inout DiffFile) -> Bool {
        guard let match = lines[index].wholeMatch(of: /^@@ -([0-9]+)(?:,([0-9]+))? \+([0-9]+)(?:,([0-9]+))? @@(.*)$/),
              var old = Int(match.1), var new = Int(match.3),
              var removed = Int(match.2 ?? "1"), var added = Int(match.4 ?? "1"),
              old <= Int.max - removed, new <= Int.max - added else { return false }
        file.lines.append(.hunk(String(match.5).trimmingCharacters(in: .whitespaces)))
        index += 1
        while removed > 0 || added > 0 {
            guard index < lines.count, let mark = lines[index].first else { return false }
            let pieces = [DiffPiece(text: String(lines[index].dropFirst()))]
            let row: DiffRow
            switch mark {
            case "-" where removed > 0:
                row = DiffRow(kind: .del, old: old, pieces: pieces)
                removed -= 1; old += 1; file.removed += 1
            case "+" where added > 0:
                row = DiffRow(kind: .add, cur: new, pieces: pieces)
                added -= 1; new += 1; file.added += 1
            case " " where removed > 0 && added > 0:
                row = DiffRow(kind: .ctx, old: old, cur: new, pieces: pieces)
                removed -= 1; added -= 1; old += 1; new += 1
            default: return false
            }
            file.lines.append(.row(row))
            index += 1
            if index < lines.count && lines[index] == "\\ No newline at end of file" {
                file.lines.append(.hunk(lines[index]))
                index += 1
            }
        }
        return true
    }

    private mutating func readUnified(_ lines: [String]) -> Bool {
        var index = 0
        func take(_ prefix: String) -> String? {
            guard index < lines.count, lines[index].hasPrefix(prefix) else { return nil }
            defer { index += 1 }
            return String(lines[index].dropFirst(prefix.count))
        }
        while index < lines.count {
            if lines[index].isEmpty { index += 1; continue }
            let before = operations.count
            let git = take("diff --git ")
            let names = git?.components(separatedBy: " b/")
            var from: String?, to: String?, mode: String?
            var deleted = false
            if let names {
                guard names.count == 2, names[0].hasPrefix("a/"), !names[1].isEmpty else { return false }
                while index < lines.count {
                    if take("index ") != nil || take("similarity index ") != nil { continue }
                    if mode == nil, let value = take("new file mode ") { mode = value; continue }
                    if !deleted && take("deleted file mode ") != nil { deleted = true; continue }
                    if from == nil, let value = take("rename from ") { from = value; continue }
                    if to == nil, let value = take("rename to ") { to = value; continue }
                    break
                }
            }
            var source = names.map { String($0[0].dropFirst(2)) }
            var target = names?[1]
            var added = mode != nil
            if let minus = take("--- ") {
                guard let plus = take("+++ ") else { return false }
                source = minus.hasPrefix("a/") ? String(minus.dropFirst(2)) : minus
                target = plus.hasPrefix("b/") ? String(plus.dropFirst(2)) : plus
                added = added || minus == "/dev/null"
                deleted = deleted || plus == "/dev/null"
            }
            guard let source, let target, !source.isEmpty, !target.isEmpty, !(added && deleted) else { return false }
            if from != nil || to != nil {
                guard let from, let to, from == source, to == target, !added, !deleted else { return false }
                operations.append(.move(from, to))
            } else if added {
                guard let bits = Int(mode ?? "100644", radix: 8), bits & 0o170000 == 0o100000 else { return false }
                operations.append(.add(target, executable: bits & 0o111 != 0))
            } else if deleted {
                operations.append(.delete(source))
            } else if source != target {
                operations.append(.move(source, target))
            }
            var file = DiffFile(path: deleted ? source : target, lines: [], added: 0, removed: 0)
            while index < lines.count && lines[index].hasPrefix("@@") {
                guard Self.hunk(lines, at: &index, file: &file) else { return false }
            }
            if file.added + file.removed > 0 { files.append(file) }
            else if operations.count == before { return false }
            paths.insert(added ? target : source)
        }
        return !paths.isEmpty
    }
}
