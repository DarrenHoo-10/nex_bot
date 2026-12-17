// Code blocks and diffs (docs/plans/2026-12-16-tone-ui-redesign.md §11, after beautifului.dev's Code
// Block): a listing with line numbers, light syntax colour and a copy button, and a unified diff with
// a +/− count, word-level marks and folded unchanged lines. Line numbers are CSS counters, so copied
// text and textContent hold only the code. Styles in ../code-block.css.
import { useState, type ReactNode } from "react";
import { Check, ChevronsUpDown, Copy, FileCode2 } from "lucide-react";
import type { DiffFile, DiffLine, DiffPiece } from "./text-diff";

const LANGUAGES: Record<string, string> = {
  ts: "TypeScript", tsx: "TSX", typescript: "TypeScript", js: "JavaScript", jsx: "JSX", javascript: "JavaScript", mjs: "JavaScript",
  py: "Python", python: "Python", sh: "Shell", bash: "Shell", zsh: "Shell", shell: "Shell", console: "Shell", ps1: "PowerShell", powershell: "PowerShell",
  json: "JSON", jsonc: "JSON", yaml: "YAML", yml: "YAML", toml: "TOML", css: "CSS", scss: "SCSS", html: "HTML", xml: "XML", sql: "SQL",
  go: "Go", rust: "Rust", rs: "Rust", swift: "Swift", kotlin: "Kotlin", kt: "Kotlin", java: "Java", c: "C", cpp: "C++", cs: "C#",
  rb: "Ruby", php: "PHP", md: "Markdown", markdown: "Markdown", diff: "Diff", patch: "Diff", dockerfile: "Dockerfile", ini: "INI",
};
const HASH_COMMENTS = new Set(["py", "python", "sh", "bash", "zsh", "shell", "console", "ps1", "powershell", "yaml", "yml", "toml", "rb", "dockerfile", "ini", "r"]);
const KEYWORDS = new Set([
  "import", "from", "export", "default", "async", "await", "function", "const", "let", "var", "return", "if", "else", "for", "while", "do",
  "switch", "case", "break", "continue", "new", "throw", "try", "catch", "finally", "class", "extends", "interface", "type", "enum",
  "public", "private", "protected", "static", "readonly", "implements", "typeof", "instanceof", "in", "of", "as", "yield", "void",
  "null", "undefined", "true", "false", "this", "super", "def", "lambda", "pass", "raise", "with", "elif", "not", "and", "or", "is",
  "None", "True", "False", "self", "fn", "pub", "use", "mod", "impl", "struct", "trait", "match", "mut", "func", "package", "go",
  "defer", "select", "chan", "echo", "then", "fi", "done", "esac", "local", "SELECT", "FROM", "WHERE", "INSERT", "UPDATE", "DELETE",
  "JOIN", "ON", "AND", "OR", "NOT", "NULL", "AS", "ORDER", "BY", "GROUP", "LIMIT", "VALUES", "INTO", "SET", "CREATE", "TABLE",
]);

/** Light colouring: strings, numbers, comments, keywords and function calls. Plain text past 2000 lines. */
function colour(line: string, language: string): ReactNode {
  const comment = HASH_COMMENTS.has(language) ? "#.*$" : language === "sql" ? "--.*$" : "//.*$|/\\*.*?\\*/";
  const token = new RegExp(`(${comment})|("(?:\\\\.|[^"\\\\])*"|'(?:\\\\.|[^'\\\\])*'|\`[^\`]*\`)|(\\b\\d[\\d_.]*\\b)|([A-Za-z_$][\\w$]*)(?=\\s*\\()|([A-Za-z_$][\\w$]*)`, "g");
  const out: ReactNode[] = [];
  let last = 0;
  for (const match of line.matchAll(token)) {
    const index = match.index ?? 0, [text, isComment, isString, isNumber, isCall, word] = match;
    const kind = isComment ? "c" : isString ? "s" : isNumber ? "n" : isCall ? (KEYWORDS.has(isCall) ? "k" : "f") : word && KEYWORDS.has(word) ? "k" : undefined;
    if (!kind) continue;
    if (index > last) out.push(line.slice(last, index));
    out.push(<span key={index} className={`tok-${kind}`}>{text}</span>);
    last = index + text.length;
  }
  if (last < line.length) out.push(line.slice(last));
  return out.length ? out : line;
}

function CopyButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <button type="button" className="code-copy" data-copied={copied ? "" : undefined} aria-label={copied ? "已复制" : "复制代码"}
      onClick={() => void navigator.clipboard?.writeText(text).then(() => { setCopied(true); setTimeout(() => setCopied(false), 1500); })}>
      {copied ? <Check size={12} strokeWidth={2.6} aria-hidden="true"/> : <Copy size={12} aria-hidden="true"/>}{copied ? "已复制" : "复制"}
    </button>
  );
}

/** A fenced code block: language, copy, numbered lines. */
export function CodeBlock({ code, language = "" }: { code: string; language?: string }) {
  const id = language.toLowerCase();
  const lines = code.replace(/\n$/, "").split("\n");
  const plain = lines.length > 2000;
  return (
    <div className="code-block" data-long={lines.length > 24 ? "" : undefined}>
      <div className="code-head">
        <span className="code-lang">{LANGUAGES[id] ?? (language || "代码")}</span>
        <CopyButton text={code.replace(/\n$/, "")}/>
      </div>
      <pre className="code-lines"><code>{lines.map((line, index) => (
        <span key={index} className="code-line">{plain ? line : colour(line, id)}</span>
      ))}</code></pre>
    </div>
  );
}

function Pieces({ pieces, language }: { pieces: DiffPiece[]; language: string }) {
  return <>{pieces.map((piece, index) => piece.change
    ? <mark key={index} data-change={piece.change}>{colour(piece.text, language)}</mark>
    : <span key={index}>{colour(piece.text, language)}</span>)}</>;
}

const extension = (path: string) => /\.([A-Za-z0-9]+)$/.exec(path)?.[1]?.toLowerCase() ?? "";

/** One file's diff: path, +N −M, then rows; folded unchanged lines open on click. */
export function DiffBlock({ file, note }: { file: DiffFile; note?: ReactNode }) {
  const [opened, setOpened] = useState<ReadonlySet<number>>(new Set());
  const language = extension(file.path);
  const row = (line: Exclude<DiffLine, { kind: "fold" | "hunk" }>, key: string | number) => (
    <span key={key} className="diff-row" data-kind={line.kind}>
      <span className="diff-num" aria-hidden="true" data-n={(line.kind === "del" ? line.old : line.cur) ?? ""}/>
      <span className="diff-text"><Pieces pieces={line.pieces} language={language}/></span>
    </span>
  );
  return (
    <div className="code-block diff-block">
      <div className="code-head">
        <FileCode2 size={14} aria-hidden="true"/>
        <span className="code-path" title={file.path}><bdi>{file.path || "改动"}</bdi></span>
        <span className="diff-stat"><span data-kind="add">+{file.added}</span><span data-kind="del">−{file.removed}</span></span>
      </div>
      <pre className="diff-lines"><code>{file.lines.map((line, index) => {
        if (line.kind === "hunk") return <span key={index} className="diff-hunk">{line.text}</span>;
        if (line.kind === "fold") {
          return opened.has(index) ? line.rows.map((inner, at) => row(inner, `${index}:${at}`))
            : <button key={index} type="button" className="diff-fold" onClick={() => setOpened(current => new Set(current).add(index))}>
              <ChevronsUpDown size={12} aria-hidden="true"/>{line.rows.length} 行未改动
            </button>;
        }
        return row(line, index);
      })}</code></pre>
      {note ? <p className="diff-note">{note}</p> : null}
    </div>
  );
}
