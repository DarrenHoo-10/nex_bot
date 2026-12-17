import Foundation

// Lightweight syntax highlighting for code blocks and diffs (docs/plans/2026-12-16-tone-ui-redesign.md §11),
// ported from `src/personal/ui/code-block.tsx`.

public enum CodeTokenKind: Sendable, Equatable {
    case plain
    case comment
    case string
    case number
    case keyword
    case call
}

public struct CodeToken: Sendable, Equatable {
    public let text: String
    public let kind: CodeTokenKind

    public init(text: String, kind: CodeTokenKind) {
        self.text = text
        self.kind = kind
    }
}

public enum CodeSyntax {
    public static let maxHighlightedLines = 2000

    private static let languages: [String: String] = [
        "ts": "TypeScript", "tsx": "TSX", "typescript": "TypeScript",
        "js": "JavaScript", "jsx": "JSX", "javascript": "JavaScript", "mjs": "JavaScript",
        "py": "Python", "python": "Python",
        "sh": "Shell", "bash": "Shell", "zsh": "Shell", "shell": "Shell", "console": "Shell",
        "ps1": "PowerShell", "powershell": "PowerShell",
        "json": "JSON", "jsonc": "JSON", "yaml": "YAML", "yml": "YAML", "toml": "TOML",
        "css": "CSS", "scss": "SCSS", "html": "HTML", "xml": "XML", "sql": "SQL",
        "go": "Go", "rust": "Rust", "rs": "Rust", "swift": "Swift",
        "kotlin": "Kotlin", "kt": "Kotlin", "java": "Java",
        "c": "C", "cpp": "C++", "cs": "C#",
        "rb": "Ruby", "php": "PHP", "md": "Markdown", "markdown": "Markdown",
        "diff": "Diff", "patch": "Diff", "dockerfile": "Dockerfile", "ini": "INI",
    ]

    private static let hashComments: Set<String> = [
        "py", "python", "sh", "bash", "zsh", "shell", "console",
        "ps1", "powershell", "yaml", "yml", "toml", "rb", "dockerfile", "ini", "r",
    ]

    private static let keywords: Set<String> = [
        "import", "from", "export", "default", "async", "await", "function", "const", "let", "var",
        "return", "if", "else", "for", "while", "do", "switch", "case", "break", "continue", "new",
        "throw", "try", "catch", "finally", "class", "extends", "interface", "type", "enum",
        "public", "private", "protected", "static", "readonly", "implements", "typeof", "instanceof",
        "in", "of", "as", "yield", "void", "null", "undefined", "true", "false", "this", "super",
        "def", "lambda", "pass", "raise", "with", "elif", "not", "and", "or", "is",
        "None", "True", "False", "self", "fn", "pub", "use", "mod", "impl", "struct", "trait",
        "match", "mut", "func", "package", "go", "defer", "select", "chan",
        "echo", "then", "fi", "done", "esac", "local",
        "SELECT", "FROM", "WHERE", "INSERT", "UPDATE", "DELETE",
        "JOIN", "ON", "AND", "OR", "NOT", "NULL", "AS", "ORDER", "BY", "GROUP", "LIMIT",
        "VALUES", "INTO", "SET", "CREATE", "TABLE",
    ]

    private static let sharedTail = #"|("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`[^`]*`)|(\b\d[\d_.]*\b)|([A-Za-z_$][A-Za-z0-9_$]*)(?=\s*\()|([A-Za-z_$][A-Za-z0-9_$]*)"#
    private static let hashRegex = try! NSRegularExpression(pattern: "(#.*$)" + sharedTail)
    private static let sqlRegex = try! NSRegularExpression(pattern: "(--.*$)" + sharedTail)
    private static let slashRegex = try! NSRegularExpression(pattern: #"(//.*$|/\*.*?\*/)"# + sharedTail)
    private static let extensionRegex = try! NSRegularExpression(pattern: #"\.([A-Za-z0-9]+)$"#)

    /// Display label for a fenced code language; "代码" when absent.
    public static func languageLabel(_ language: String) -> String {
        let trimmed = language.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "代码" }
        return languages[trimmed.lowercased()] ?? trimmed
    }

    /// Lowercased file extension used to pick comment syntax for diff blocks.
    public static func extensionLanguage(of path: String) -> String {
        let range = NSRange(path.startIndex..., in: path)
        guard let match = extensionRegex.firstMatch(in: path, range: range),
              let extRange = Range(match.range(at: 1), in: path) else { return "" }
        return path[extRange].lowercased()
    }

    /// Light colouring: strings, numbers, comments, keywords and function calls.
    public static func tokenize(_ line: String, language: String) -> [CodeToken] {
        guard !line.isEmpty else { return [] }
        let id = language.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        let regex = hashComments.contains(id) ? hashRegex : (id == "sql" ? sqlRegex : slashRegex)
        let nsRange = NSRange(line.startIndex..., in: line)
        let matches = regex.matches(in: line, range: nsRange)
        guard !matches.isEmpty else { return [CodeToken(text: line, kind: .plain)] }

        var out: [CodeToken] = []
        var cursor = line.startIndex

        for match in matches {
            guard let fullRange = Range(match.range, in: line) else { continue }
            let kind: CodeTokenKind?
            if match.range(at: 1).location != NSNotFound {
                kind = .comment
            } else if match.range(at: 2).location != NSNotFound {
                kind = .string
            } else if match.range(at: 3).location != NSNotFound {
                kind = .number
            } else if match.range(at: 4).location != NSNotFound, let callRange = Range(match.range(at: 4), in: line) {
                kind = keywords.contains(String(line[callRange])) ? .keyword : .call
            } else if match.range(at: 5).location != NSNotFound, let wordRange = Range(match.range(at: 5), in: line) {
                kind = keywords.contains(String(line[wordRange])) ? .keyword : nil
            } else {
                kind = nil
            }
            guard let kind else { continue }
            if fullRange.lowerBound > cursor {
                out.append(CodeToken(text: String(line[cursor..<fullRange.lowerBound]), kind: .plain))
            }
            out.append(CodeToken(text: String(line[fullRange]), kind: kind))
            cursor = fullRange.upperBound
        }

        if cursor < line.endIndex {
            out.append(CodeToken(text: String(line[cursor...]), kind: .plain))
        }
        return out.isEmpty ? [CodeToken(text: line, kind: .plain)] : out
    }
}
