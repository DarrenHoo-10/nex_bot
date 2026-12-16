import Foundation

// Folders on a computer for the new-session page, and how full a session's context is. Ports of
// `directory-source.ts` and the context ring of `Composer.tsx`.

public struct CliDirEntry: Sendable, Hashable, Identifiable, Decodable {
    public var name: String
    public var path: String
    public var git: Bool
    public var id: String { path }
    public init(name: String, path: String, git: Bool = false) { self.name = name; self.path = path; self.git = git }
    enum CodingKeys: String, CodingKey { case name, path, git }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = try c.decode(String.self, forKey: .name)
        path = try c.decode(String.self, forKey: .path)
        git = (try? c.decodeIfPresent(Bool.self, forKey: .git)) ?? false
    }
}

/// `GET /api/cli-agents/dirs`: one folder's sub-folders; `path` "" is the roots view.
public struct CliDirListing: Sendable, Hashable, Decodable {
    public var path: String
    public var parent: String?
    public var exists: Bool
    public var git: Bool
    public var entries: [CliDirEntry]
    public init(path: String, parent: String? = nil, exists: Bool = true, git: Bool = false, entries: [CliDirEntry] = []) {
        self.path = path; self.parent = parent; self.exists = exists; self.git = git; self.entries = entries
    }
    enum CodingKeys: String, CodingKey { case path, parent, exists, git, entries }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        path = try c.decode(String.self, forKey: .path)
        parent = try? c.decodeIfPresent(String.self, forKey: .parent)
        exists = (try? c.decode(Bool.self, forKey: .exists)) ?? false
        git = (try? c.decodeIfPresent(Bool.self, forKey: .git)) ?? false
        entries = (try? c.decodeIfPresent(LossyList<CliDirEntry>.self, forKey: .entries))?.values ?? []
    }
}

public struct CliGitWorktree: Sendable, Hashable, Decodable {
    public let path: String
    public let branch: String?
    public init(path: String, branch: String? = nil) {
        self.path = path
        self.branch = branch
    }
}

public struct CliNamedWorktree: Sendable, Hashable, Identifiable, Decodable {
    public var id: String
    public var deviceId: String
    public var repoRoot: String
    public var path: String
    public var name: String
    public var branch: String?
    public var stale: Bool
    public var lastUsedAt: Int?
    public var createdAt: Int
    public var updatedAt: Int

    public init(
        id: String,
        deviceId: String,
        repoRoot: String,
        path: String,
        name: String,
        branch: String? = nil,
        stale: Bool = false,
        lastUsedAt: Int? = nil,
        createdAt: Int = 0,
        updatedAt: Int = 0
    ) {
        self.id = id
        self.deviceId = deviceId
        self.repoRoot = repoRoot
        self.path = path
        self.name = name
        self.branch = branch
        self.stale = stale
        self.lastUsedAt = lastUsedAt
        self.createdAt = createdAt
        self.updatedAt = updatedAt
    }

    enum CodingKeys: String, CodingKey {
        case id, deviceId, repoRoot, path, name, branch, stale, lastUsedAt, createdAt, updatedAt
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        deviceId = try c.decode(String.self, forKey: .deviceId)
        repoRoot = try c.decode(String.self, forKey: .repoRoot)
        path = try c.decode(String.self, forKey: .path)
        name = try c.decode(String.self, forKey: .name)
        branch = try? c.decodeIfPresent(String.self, forKey: .branch)
        stale = (try? c.decodeIfPresent(Bool.self, forKey: .stale)) ?? false
        lastUsedAt = try? c.decodeIfPresent(Int.self, forKey: .lastUsedAt)
        createdAt = (try? c.decodeIfPresent(Int.self, forKey: .createdAt)) ?? 0
        updatedAt = (try? c.decodeIfPresent(Int.self, forKey: .updatedAt)) ?? 0
    }
}

public struct CliWorktreeClassification: Sendable, Hashable {
    public enum Kind: Sendable, Hashable { case local, tool }
    public var kind: Kind
    public var tool: String?
    public var folder: String

    public init(kind: Kind, tool: String? = nil, folder: String) {
        self.kind = kind
        self.tool = tool
        self.folder = folder
    }
}

public enum CliWorktrees {
    public static let nameMaxLength = 60

    public static func normalizePathKey(_ raw: String) -> String {
        var s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if s.lowercased().hasPrefix(#"\\?\unc\"#) {
            s = #"\\"# + s.dropFirst(8)
        } else if s.hasPrefix(#"\\?\"#) {
            s = String(s.dropFirst(4))
        }
        var out = ""
        var prevSlash = false
        for ch in s {
            if ch == "\\" || ch == "/" {
                if !prevSlash { out.append("/") }
                prevSlash = true
            } else {
                out.append(ch)
                prevSlash = false
            }
        }
        if out == "/" { return "/" }
        let chars = Array(out)
        if chars.count == 2 && chars[0].isLetter && chars[1] == ":" {
            return String(chars[0]).lowercased() + ":/"
        }
        if chars.count == 3 && chars[0].isLetter && chars[1] == ":" && chars[2] == "/" {
            return String(chars[0]).lowercased() + ":/"
        }
        while out.count > 1 && out.hasSuffix("/") { out.removeLast() }
        return out.lowercased()
    }

    public static func classifyPath(_ rawPath: String) -> CliWorktreeClassification {
        let key = normalizePathKey(rawPath)
        var cleaned = rawPath
        if cleaned.hasPrefix(#"\\?\"#) { cleaned = String(cleaned.dropFirst(4)) }
        let parts = cleaned.split { $0 == "/" || $0 == "\\" }.map(String.init).filter { !$0.isEmpty }
        let base = parts.last ?? rawPath
        let tail2 = parts.count >= 2 ? "\(parts[parts.count - 2])/\(base)" : base

        if key.contains("/.codex/worktrees/") { return CliWorktreeClassification(kind: .tool, tool: "Codex", folder: tail2) }
        if key.contains("/.gemini/antigravity/worktrees/") { return CliWorktreeClassification(kind: .tool, tool: "Gemini", folder: base) }
        if key.contains("/.claude/worktrees/") { return CliWorktreeClassification(kind: .tool, tool: "Claude", folder: base) }
        if key.contains("/.zcode/worktrees/") { return CliWorktreeClassification(kind: .tool, tool: "ZCode", folder: tail2) }
        if key.contains("/appdata/local/temp/") || key.hasPrefix("/private/tmp/") || key.hasPrefix("/tmp/") {
            return CliWorktreeClassification(kind: .tool, tool: "临时", folder: base)
        }
        if base.range(of: #"-team-[a-z0-9]+$"#, options: [.regularExpression, .caseInsensitive]) != nil
            || key.range(of: #"/.nexbot-worktrees/.*/.nexbot-worktrees/"#, options: .regularExpression) != nil {
            return CliWorktreeClassification(kind: .tool, tool: "协作", folder: base)
        }
        return CliWorktreeClassification(kind: .local, tool: nil, folder: base)
    }

    public static func suggestAlias(path: String, branch: String?) -> String {
        let info = classifyPath(path)
        let leaf = branch?.split(separator: "/").last.map(String.init) ?? info.folder
        let raw = leaf.replacingOccurrences(of: #"[-_]+"#, with: " ", options: .regularExpression)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return String((raw.isEmpty ? info.folder : raw).prefix(nameMaxLength))
    }

    public static func occupiedBranchLabel(
        branch: String,
        activePath: String?,
        worktrees: [CliGitWorktree],
        repoRoot: String?,
        namedWorktrees: [CliNamedWorktree]
    ) -> String? {
        guard !branch.isEmpty, let activePath, !activePath.isEmpty, !worktrees.isEmpty else { return nil }
        let activeKey = normalizePathKey(activePath)
        guard let holder = worktrees.first(where: { $0.branch == branch && normalizePathKey($0.path) != activeKey }) else { return nil }
        let holderKey = normalizePathKey(holder.path)
        let mainKey = normalizePathKey(repoRoot ?? worktrees[0].path)
        if holderKey == mainKey { return "主工作树占用" }
        if let alias = namedWorktrees.first(where: { normalizePathKey($0.path) == holderKey }) {
            return "\(alias.name)占用"
        }
        return "其他工作树占用"
    }

    public static func sortByRecency(_ items: [CliNamedWorktree]) -> [CliNamedWorktree] {
        items.sorted { a, b in
            let aTime = a.lastUsedAt ?? a.createdAt
            let bTime = b.lastUsedAt ?? b.createdAt
            if aTime != bTime { return aTime > bTime }
            if a.updatedAt != b.updatedAt { return a.updatedAt > b.updatedAt }
            return a.id > b.id
        }
    }
}

/// Branches, registered checkouts and dirty state reported by the device.
public struct CliGitBranches: Sendable, Hashable, Decodable {
    public var git: Bool
    public var current: String?
    public var dirty: Bool
    public var branches: [String]
    public var worktrees: [CliGitWorktree] = []
    public var repoRoot: String?
    public var namedWorktrees: [CliNamedWorktree] = []
    public init(
        git: Bool = false,
        current: String? = nil,
        dirty: Bool = false,
        branches: [String] = [],
        worktrees: [CliGitWorktree] = [],
        repoRoot: String? = nil,
        namedWorktrees: [CliNamedWorktree] = []
    ) {
        self.git = git; self.current = current; self.dirty = dirty; self.branches = branches
        self.worktrees = worktrees; self.repoRoot = repoRoot; self.namedWorktrees = namedWorktrees
    }
    enum CodingKeys: String, CodingKey { case git, current, dirty, branches, worktrees, repoRoot, namedWorktrees }
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        git = (try? c.decodeIfPresent(Bool.self, forKey: .git)) ?? false
        current = try? c.decodeIfPresent(String.self, forKey: .current)
        dirty = (try? c.decodeIfPresent(Bool.self, forKey: .dirty)) ?? false
        branches = (try? c.decodeIfPresent([String].self, forKey: .branches)) ?? []
        worktrees = (try? c.decodeIfPresent(LossyList<CliGitWorktree>.self, forKey: .worktrees))?.values ?? []
        repoRoot = try? c.decodeIfPresent(String.self, forKey: .repoRoot)
        namedWorktrees = (try? c.decodeIfPresent(LossyList<CliNamedWorktree>.self, forKey: .namedWorktrees))?.values ?? []
    }
}

public enum CliPaths {
    static func isDrive(_ path: String) -> Bool {
        let chars = Array(path)
        return chars.count >= 2 && chars[0].isLetter && chars[0].isASCII && chars[1] == ":" && (chars.count == 2 || (chars.count == 3 && (chars[2] == "\\" || chars[2] == "/")))
    }
    static func isWindows(_ path: String) -> Bool {
        let chars = Array(path)
        return path.hasPrefix("\\\\") || (chars.count >= 2 && chars[0].isLetter && chars[1] == ":")
    }
    public static func separator(_ path: String) -> String { isWindows(path) ? "\\" : "/" }

    /// Drive paths keep their trailing separator (`D:\`); anything else loses it.
    public static func clean(_ path: String) -> String {
        let trimmed = path.trimmingCharacters(in: .whitespaces)
        if isDrive(trimmed) { return String(trimmed.prefix(2)) + "\\" }
        if trimmed == "/" { return "/" }
        var out = trimmed
        while out.count > 1, out.hasSuffix("/") || out.hasSuffix("\\") { out.removeLast() }
        return out
    }

    public static func isAbsolute(_ path: String) -> Bool { CliSessions.isAbsoluteCwd(path) || isDrive(path) }

    public static func parent(_ path: String) -> String? {
        let c = clean(path)
        if c.isEmpty || c == "/" || (isDrive(c) && c.count == 3) { return nil }
        guard let at = c.lastIndex(where: { $0 == "\\" || $0 == "/" }) else { return nil }
        let up = String(c[c.startIndex..<at])
        if up.count == 2, isDrive(up) { return up + "\\" }
        return up.isEmpty ? "/" : up
    }

    public static func join(_ base: String, _ name: String) -> String {
        let c = clean(base), sep = separator(c)
        let tail = name.trimmingCharacters(in: CharacterSet(charactersIn: "\\/")).replacingOccurrences(of: sep == "\\" ? "/" : "\\", with: sep)
        return (c.hasSuffix(sep) ? c : c + sep) + tail
    }

    public static func name(_ path: String) -> String {
        let c = clean(path)
        if c == "/" || (isDrive(c) && c.count == 3) { return c }
        return c.split(whereSeparator: { $0 == "/" || $0 == "\\" }).last.map(String.init) ?? c
    }

    /// The folders from the top down to `path`, for breadcrumbs.
    public static func crumbs(_ path: String) -> [(label: String, path: String)] {
        var out: [(String, String)] = []
        var at: String? = path.isEmpty ? nil : clean(path)
        while let current = at { out.insert((name(current), current), at: 0); at = parent(current) }
        return out
    }

    public enum Query: Equatable { case filter(String), path(String) }

    /// What the picker's text box means: a filter on the current folder, or a path (absolute, or below the current folder).
    public static func read(_ query: String, current: String) -> Query {
        let text = query.trimmingCharacters(in: .whitespaces)
        if text.isEmpty { return .filter("") }
        if isAbsolute(text) { return .path(clean(text)) }
        if text.contains("/") || text.contains("\\"), !current.isEmpty { return .path(join(current, text)) }
        return .filter(text)
    }

    /// A folder name a computer accepts.
    public static func validName(_ name: String) -> Bool {
        let bad = CharacterSet(charactersIn: "<>:\"|?*\\/").union(.controlCharacters)
        return !name.isEmpty && name.count <= 120 && name.rangeOfCharacter(from: bad) == nil && !name.hasSuffix(".") && !name.hasSuffix(" ")
    }
}

public enum CliContext {
    /// Clamp only the graphic; a harness can report more than the nominal window.
    public static func share(_ usage: CliContextUsage?) -> Double? {
        guard let usage, let window = usage.window, window > 0 else { return nil }
        let ratio = max(0, Double(usage.used) / Double(window))
        return Int(exactly: (ratio * 100).rounded()) == nil ? nil : ratio
    }

    public enum Level: String, Sendable { case none, low, high, full }
    /// calm below 70%, a warning to 90%, then the session is about to compact
    public static func level(_ usage: CliContextUsage?) -> Level {
        guard let s = share(usage) else { return .none }
        return s >= 0.9 ? .full : s >= 0.7 ? .high : .low
    }

    /// Tokens in K/M like the CLIs and the assistant's usage: 950, 47.5K, 475K, 1M.
    public static func tokens(_ value: Int) -> String { Usage.compactTokens(value) }

    public static func summary(_ usage: CliContextUsage?) -> String {
        guard let usage else { return "上下文用量：暂无记录" }
        guard let s = share(usage), let window = usage.window else { return "上下文已用 \(tokens(usage.used))" }
        return "上下文 \(Int((s * 100).rounded()))% · \(tokens(usage.used)) / \(tokens(window))"
    }
}
