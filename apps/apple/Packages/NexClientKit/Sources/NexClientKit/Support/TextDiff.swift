import Foundation

// Line and word diffs for code views (docs/plans/2026-12-16-tone-ui-redesign.md §11),
// ported from `src/personal/ui/text-diff.ts`.

public enum DiffKind: String, Sendable, Hashable {
    case ctx, add, del
}

public enum DiffChange: String, Sendable, Hashable {
    case add, del
}

public struct DiffPiece: Sendable, Hashable {
    public var text: String
    public var change: DiffChange?

    public init(text: String, change: DiffChange? = nil) {
        self.text = text
        self.change = change
    }
}

public struct DiffRow: Sendable, Hashable {
    public var kind: DiffKind
    public var old: Int?
    public var cur: Int?
    public var pieces: [DiffPiece]

    public init(kind: DiffKind, old: Int? = nil, cur: Int? = nil, pieces: [DiffPiece]) {
        self.kind = kind
        self.old = old
        self.cur = cur
        self.pieces = pieces
    }
}

public enum DiffLine: Sendable, Hashable {
    case row(DiffRow)
    /// Unchanged lines folded away; shown when expanded.
    case fold([DiffRow])
    /// A hunk header of a patch (`@@ ... @@`), shown as a quiet separator.
    case hunk(String)
}

public struct DiffFile: Sendable, Hashable {
    public var path: String
    public var lines: [DiffLine]
    public var added: Int
    public var removed: Int

    public init(path: String, lines: [DiffLine], added: Int, removed: Int) {
        self.path = path
        self.lines = lines
        self.added = added
        self.removed = removed
    }
}

public enum DiffOp: Sendable, Equatable {
    case equal
    case delete
    case insert
}

public enum TextDiff {
    /// Beyond this many lines a diff is shown as a plain replacement rather than computed.
    public static let maxLines = 6000
    /// Beyond this many differing lines the edit script stops and falls back to a replacement.
    public static let maxEdits = 2000

    private static let patchCommandRegex = try! NSRegularExpression(pattern: #"^\*\*\* (Update File|Add File|Delete File|Move to): (.+)$"#)
    private static let gitDiffRegex = try! NSRegularExpression(pattern: #"^diff --git a/(.+?) b/(.+)$"#)
    private static let hunkNumbersRegex = try! NSRegularExpression(pattern: #"^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@"#)
    private static let hunkStripRegex = try! NSRegularExpression(pattern: #"^@@.*?@@ ?"#)
    private static let hunkPrefixStripRegex = try! NSRegularExpression(pattern: #"^@@ ?"#)

    /// Myers' shortest edit script. Snapshots only the reachable diagonals, so memory grows with
    /// the number of differences, not with the length of the texts.
    public static func editScript<T: Equatable>(_ a: [T], _ b: [T]) -> [DiffOp]? {
        let n = a.count
        let m = b.count
        if n == 0 { return Array(repeating: .insert, count: m) }
        if m == 0 { return Array(repeating: .delete, count: n) }
        let limit = min(n + m, maxEdits)
        let offset = limit + 1
        var v = Array(repeating: 0, count: 2 * limit + 3)
        var trace: [[Int]] = []
        trace.reserveCapacity(min(limit + 1, 64))
        var reached = -1

        for d in 0...limit {
            if reached >= 0 { break }
            trace.append(Array(v[(offset - d - 1)..<(offset + d + 2)]))
            var k = -d
            while k <= d {
                var x: Int
                if k == -d || (k != d && v[offset + k - 1] < v[offset + k + 1]) {
                    x = v[offset + k + 1]
                } else {
                    x = v[offset + k - 1] + 1
                }
                var y = x - k
                while x < n && y < m && a[x] == b[y] {
                    x += 1
                    y += 1
                }
                v[offset + k] = x
                if x >= n && y >= m {
                    reached = d
                    break
                }
                k += 2
            }
        }
        guard reached >= 0 else { return nil }

        var ops: [DiffOp] = []
        var x = n
        var y = m
        if reached > 0 {
            for d in stride(from: reached, through: 1, by: -1) {
                let snap = trace[d]
                func at(_ k: Int) -> Int { snap[k + d + 1] }
                let k = x - y
                let prevK: Int
                if k == -d || (k != d && at(k - 1) < at(k + 1)) {
                    prevK = k + 1
                } else {
                    prevK = k - 1
                }
                let prevX = at(prevK)
                let prevY = prevX - prevK
                while x > prevX && y > prevY {
                    ops.append(.equal)
                    x -= 1
                    y -= 1
                }
                ops.append(prevK == k + 1 ? .insert : .delete)
                x = prevX
                y = prevY
            }
        }
        while x > 0 && y > 0 {
            ops.append(.equal)
            x -= 1
            y -= 1
        }
        return ops.reversed()
    }

    private static func isASCIIWord(_ ch: Character) -> Bool {
        guard ch.unicodeScalars.count == 1, let scalar = ch.unicodeScalars.first else { return false }
        return (scalar >= "a" && scalar <= "z")
            || (scalar >= "A" && scalar <= "Z")
            || (scalar >= "0" && scalar <= "9")
            || scalar == "_"
    }

    private static func isWhitespaceChar(_ ch: Character) -> Bool {
        ch.isWhitespace || ch.isNewline
    }

    /// Words, runs of spaces, and single other characters (so Chinese compares character by character).
    private static func tokenize(_ text: String) -> [String] {
        var tokens: [String] = []
        var index = text.startIndex
        while index < text.endIndex {
            let ch = text[index]
            if isASCIIWord(ch) {
                let start = index
                index = text.index(after: index)
                while index < text.endIndex && isASCIIWord(text[index]) {
                    index = text.index(after: index)
                }
                tokens.append(String(text[start..<index]))
            } else if isWhitespaceChar(ch) {
                let start = index
                index = text.index(after: index)
                while index < text.endIndex && isWhitespaceChar(text[index]) {
                    index = text.index(after: index)
                }
                tokens.append(String(text[start..<index]))
            } else {
                tokens.append(String(ch))
                index = text.index(after: index)
            }
        }
        return tokens
    }

    private static func mergePieces(_ pieces: [DiffPiece]) -> [DiffPiece] {
        var out: [DiffPiece] = []
        out.reserveCapacity(pieces.count)
        for piece in pieces {
            if !out.isEmpty && out[out.count - 1].change == piece.change {
                out[out.count - 1].text += piece.text
            } else {
                out.append(piece)
            }
        }
        return out
    }

    /// Word-level marks for a removed line and the line that replaced it; nil when the two have
    /// too little in common for marks to help.
    public static func wordPieces(_ before: String, _ after: String) -> ([DiffPiece], [DiffPiece])? {
        let a = tokenize(before)
        let b = tokenize(after)
        guard !a.isEmpty, !b.isEmpty, a.count <= 60_000 / b.count else { return nil }
        guard let ops = editScript(a, b) else { return nil }
        var del: [DiffPiece] = []
        var add: [DiffPiece] = []
        var i = 0
        var j = 0
        var same = 0
        for op in ops {
            switch op {
            case .equal:
                let tok = a[i]
                if !tok.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    same += tok.count
                }
                del.append(DiffPiece(text: tok))
                add.append(DiffPiece(text: b[j]))
                i += 1
                j += 1
            case .delete:
                del.append(DiffPiece(text: a[i], change: .del))
                i += 1
            case .insert:
                add.append(DiffPiece(text: b[j], change: .add))
                j += 1
            }
        }
        let beforeNonWS = before.unicodeScalars.filter { !$0.properties.isWhitespace }.count
        let afterNonWS = after.unicodeScalars.filter { !$0.properties.isWhitespace }.count
        let longest = max(beforeNonWS, afterNonWS)
        guard longest > 0, Double(same) / Double(longest) >= 0.35 else { return nil }
        return (mergePieces(del), mergePieces(add))
    }

    /// Pairs each run of removed lines with the added run right after it, line by line, for word marks.
    private static func markWords(_ rows: [DiffRow]) -> [DiffRow] {
        var result = rows
        var i = 0
        while i < result.count {
            if result[i].kind != .del {
                i += 1
                continue
            }
            var j = i
            while j < result.count && result[j].kind == .del { j += 1 }
            var k = j
            while k < result.count && result[k].kind == .add { k += 1 }
            let pairCount = min(j - i, k - j)
            for p in 0..<pairCount {
                let delText = result[i + p].pieces.map(\.text).joined()
                let addText = result[j + p].pieces.map(\.text).joined()
                if let (delPieces, addPieces) = wordPieces(delText, addText) {
                    result[i + p].pieces = delPieces
                    result[j + p].pieces = addPieces
                }
            }
            i = k
        }
        return result
    }

    private static func splitLines(_ text: String) -> [String] {
        guard !text.isEmpty else { return [] }
        let normalized = text
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
        var lines = normalized.components(separatedBy: "\n")
        if lines.count > 1 && lines.last == "" {
            lines.removeLast()
        }
        return lines
    }

    /// Rows of a unified diff between two texts, numbered from `firstLine` (1 when unknown).
    public static func diffTexts(_ before: String, _ after: String, firstLine: Int = 1) -> [DiffRow] {
        let a = splitLines(before)
        let b = splitLines(after)
        let ops = a.count + b.count <= maxLines ? editScript(a, b) : nil
        let script = ops ?? (Array(repeating: .delete, count: a.count) + Array(repeating: .insert, count: b.count))
        var rows: [DiffRow] = []
        rows.reserveCapacity(script.count)
        var i = 0
        var j = 0
        for op in script {
            switch op {
            case .equal:
                rows.append(DiffRow(kind: .ctx, old: firstLine + i, cur: firstLine + j, pieces: [DiffPiece(text: a[i])]))
                i += 1
                j += 1
            case .delete:
                rows.append(DiffRow(kind: .del, old: firstLine + i, pieces: [DiffPiece(text: a[i])]))
                i += 1
            case .insert:
                rows.append(DiffRow(kind: .add, cur: firstLine + j, pieces: [DiffPiece(text: b[j])]))
                j += 1
            }
        }
        return markWords(rows)
    }

    /// Keeps `context` unchanged lines around each change and folds the longer unchanged runs.
    public static func foldContext(_ rows: [DiffRow], context: Int = 3) -> [DiffLine] {
        var out: [DiffLine] = []
        var i = 0
        while i < rows.count {
            if rows[i].kind != .ctx {
                out.append(.row(rows[i]))
                i += 1
                continue
            }
            var j = i
            while j < rows.count && rows[j].kind == .ctx { j += 1 }
            let head = i == 0 ? 0 : context
            let tail = j == rows.count ? 0 : context
            if j - i > head + tail + 1 {
                for idx in i..<(i + head) { out.append(.row(rows[idx])) }
                out.append(.fold(Array(rows[(i + head)..<(j - tail)])))
                for idx in (j - tail)..<j { out.append(.row(rows[idx])) }
            } else {
                for idx in i..<j { out.append(.row(rows[idx])) }
            }
            i = j
        }
        return out
    }

    private static func countLines(_ lines: [DiffLine], kind: DiffKind) -> Int {
        lines.reduce(0) { sum, line in
            if case .row(let row) = line, row.kind == kind { return sum + 1 }
            return sum
        }
    }

    /// One file's diff between two texts, folded for reading.
    public static func diffFile(path: String, before: String, after: String) -> DiffFile {
        let lines = foldContext(diffTexts(before, after))
        return DiffFile(path: path, lines: lines, added: countLines(lines, kind: .add), removed: countLines(lines, kind: .del))
    }

    /// Whether a text reads as a patch: unified diff (`diff --git`, `---`/`+++`, `@@`) or Codex `apply_patch`.
    public static func looksLikePatch(_ text: String) -> Bool {
        let lines = splitLines(text)
        var hasHunk = false
        var hasChange = false
        for line in lines {
            if line.hasPrefix("*** Begin Patch")
                || line.hasPrefix("*** Update File:")
                || line.hasPrefix("*** Add File:")
                || line.hasPrefix("*** Delete File:")
                || line.hasPrefix("diff --git ") {
                return true
            }
            if line.hasPrefix("@@ "), line.dropFirst(3).contains("@@") {
                hasHunk = true
            }
            if line.hasPrefix("+") || line.hasPrefix("-") {
                hasChange = true
            }
            if hasHunk && hasChange { return true }
        }
        return false
    }

    private enum RawPatchEntry {
        case row(DiffRow)
        case hunk(String)
    }

    private struct RawPatchFile {
        var path: String
        var rows: [RawPatchEntry]
    }

    /// Files of a unified diff or a Codex `apply_patch`, with word marks between paired lines.
    public static func parsePatch(_ text: String) -> [DiffFile] {
        var files: [RawPatchFile] = []
        var activeIndex: Int?
        var oldNum: Int?
        var curNum: Int?
        var gitHeader = false

        func openFile(_ path: String) {
            files.append(RawPatchFile(path: path, rows: []))
            activeIndex = files.count - 1
            oldNum = nil
            curNum = nil
        }

        let lines = splitLines(text)
        var i = 0
        while i < lines.count {
            let line = lines[i]
            let fullRange = NSRange(line.startIndex..., in: line)

            if let match = patchCommandRegex.firstMatch(in: line, range: fullRange),
               let r1 = Range(match.range(at: 1), in: line),
               let r2 = Range(match.range(at: 2), in: line) {
                let verb = String(line[r1])
                let target = String(line[r2]).trimmingCharacters(in: .whitespacesAndNewlines)
                if verb == "Move to", let idx = activeIndex {
                    files[idx].path = target
                } else {
                    openFile(target)
                }
                i += 1
                continue
            }

            if line.hasPrefix("*** Begin Patch")
                || line.hasPrefix("*** End Patch")
                || line == "*** End of File"
                || line.hasPrefix("\\ No newline") {
                i += 1
                continue
            }

            if let match = gitDiffRegex.firstMatch(in: line, range: fullRange),
               let r2 = Range(match.range(at: 2), in: line) {
                openFile(String(line[r2]))
                gitHeader = true
                i += 1
                continue
            }

            if line.hasPrefix("index ")
                || line.hasPrefix("new file mode")
                || line.hasPrefix("deleted file mode")
                || line.hasPrefix("similarity index")
                || line.hasPrefix("rename from ")
                || line.hasPrefix("rename to ") {
                i += 1
                continue
            }

            // A file header is a `---` line followed by `+++`; a lone `--- x` inside a hunk is a removed line.
            if line.hasPrefix("--- "), i + 1 < lines.count, lines[i + 1].hasPrefix("+++ ") {
                var minus = String(line.dropFirst(4))
                if minus.hasPrefix("a/") { minus = String(minus.dropFirst(2)) }
                minus = minus.trimmingCharacters(in: .whitespacesAndNewlines)

                var plus = String(lines[i + 1].dropFirst(4))
                if plus.hasPrefix("b/") { plus = String(plus.dropFirst(2)) }
                plus = plus.trimmingCharacters(in: .whitespacesAndNewlines)

                let path = plus != "/dev/null" ? plus : (minus != "/dev/null" ? minus : "")
                if gitHeader, let idx = activeIndex {
                    if files[idx].path.isEmpty { files[idx].path = path }
                } else {
                    openFile(path)
                }
                gitHeader = false
                i += 2
                continue
            }

            if line.hasPrefix("@@") {
                gitHeader = false
                if activeIndex == nil { openFile("") }
                let numbersMatch = hunkNumbersRegex.firstMatch(in: line, range: fullRange)
                if let numbersMatch,
                   let r1 = Range(numbersMatch.range(at: 1), in: line),
                   let r2 = Range(numbersMatch.range(at: 2), in: line) {
                    oldNum = Int(line[r1])
                    curNum = Int(line[r2])
                    let label = hunkStripRegex
                        .stringByReplacingMatches(in: line, range: fullRange, withTemplate: "")
                        .trimmingCharacters(in: .whitespacesAndNewlines)
                    files[activeIndex!].rows.append(.hunk(label))
                } else {
                    oldNum = nil
                    curNum = nil
                    let label = hunkPrefixStripRegex
                        .stringByReplacingMatches(in: line, range: fullRange, withTemplate: "")
                        .trimmingCharacters(in: .whitespacesAndNewlines)
                    files[activeIndex!].rows.append(.hunk(label))
                }
                i += 1
                continue
            }

            guard let idx = activeIndex else {
                i += 1
                continue
            }

            if line.hasPrefix("+") {
                let num = curNum
                if let c = curNum { curNum = c + 1 }
                files[idx].rows.append(.row(DiffRow(kind: .add, cur: num, pieces: [DiffPiece(text: String(line.dropFirst()))])))
            } else if line.hasPrefix("-") {
                let num = oldNum
                if let o = oldNum { oldNum = o + 1 }
                files[idx].rows.append(.row(DiffRow(kind: .del, old: num, pieces: [DiffPiece(text: String(line.dropFirst()))])))
            } else if line.hasPrefix(" ") || line.isEmpty {
                let oNum = oldNum
                let cNum = curNum
                if let o = oldNum { oldNum = o + 1 }
                if let c = curNum { curNum = c + 1 }
                let body = line.isEmpty ? "" : String(line.dropFirst())
                files[idx].rows.append(.row(DiffRow(kind: .ctx, old: oNum, cur: cNum, pieces: [DiffPiece(text: body)])))
            }
            i += 1
        }

        return files.compactMap { entry -> DiffFile? in
            let hasChanges = entry.rows.contains { item in
                if case .row(let row) = item { return row.kind == .add || row.kind == .del }
                return false
            }
            guard hasChanges else { return nil }

            // Word marks pair lines within one hunk, never across hunks.
            var outLines: [DiffLine] = []
            var run: [DiffRow] = []
            for item in entry.rows {
                switch item {
                case .hunk(let text):
                    if !run.isEmpty {
                        outLines.append(contentsOf: markWords(run).map(DiffLine.row))
                        run.removeAll(keepingCapacity: true)
                    }
                    if !text.isEmpty {
                        outLines.append(.hunk(text))
                    }
                case .row(let row):
                    run.append(row)
                }
            }
            if !run.isEmpty {
                outLines.append(contentsOf: markWords(run).map(DiffLine.row))
            }
            return DiffFile(
                path: entry.path,
                lines: outLines,
                added: countLines(outLines, kind: .add),
                removed: countLines(outLines, kind: .del)
            )
        }
    }
}
