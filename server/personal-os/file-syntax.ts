// Lexical highlighting over the displayed source. Offsets are UTF-16, the same
// units used by DOM ranges, NSString and stored file annotations.
import type { FileSyntaxKind, FileSyntaxSpan } from "../../shared/chat-file-formats.ts";
type Rule = [FileSyntaxKind, RegExp];

const keywords: Record<string, string> = {
  java: "abstract assert boolean break byte case catch char class continue default do double else enum exports extends final finally float for if implements import instanceof int interface long module native new package permits private protected public record requires return sealed short static strictfp super switch synchronized this throw throws transient try var void volatile while yield",
  go: "break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var",
  gomod: "go module require replace retract exclude toolchain tool use",
  javascript: "as async await break case catch class const continue debugger default delete do else export extends finally for from function get if import in instanceof let new of return set static super switch this throw try typeof var void while with yield",
  typescript: "abstract any asserts bigint boolean constructor declare enum implements infer interface is keyof module namespace never number override private protected public readonly satisfies string symbol type unknown using",
  c: "auto break case char const continue default do double else enum extern float for goto if inline int long register restrict return short signed sizeof static struct switch typedef union unsigned void volatile while",
  cpp: "alignas alignof bool catch class concept constexpr consteval decltype delete explicit export friend namespace new noexcept operator override private protected public requires template this throw try typename using virtual",
  csharp: "abstract as async await base bool break byte case catch char class const continue decimal default delegate do double else enum event explicit extern finally fixed float for foreach from get if implicit in init int interface internal is lock long namespace new object operator out override params partial private protected public readonly record ref required return sealed set short static string struct switch this throw try typeof uint ulong unchecked unsafe ushort using var virtual void where while yield",
  objc: "autoreleasepool class dynamic end implementation interface nonatomic property protocol selector self super synthesize",
  rust: "as async await break const continue crate dyn else enum extern fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait type unsafe use where while",
  python: "and as assert async await break case class continue def del elif else except finally for from global if import in is lambda match nonlocal not or pass raise return try while with yield",
  swift: "actor any as associatedtype async await break case catch class continue default defer deinit do else enum extension fallthrough fileprivate final for func guard if import in init inout internal is let nonisolated open operator override private protocol public repeat return self Self some static struct subscript super switch throw throws try typealias var where while",
  kotlin: "abstract actual annotation as break by catch class companion const constructor continue data delegate do else enum expect external final finally for fun get if import in infix init inline inner interface internal is lateinit object open operator out override package private protected public return sealed set super suspend this throw try typealias val var when where while",
  scala: "abstract case catch class def do else enum export extends final finally for given if implicit import lazy match new object override package private protected return sealed then throw trait try type val var while with yield",
  groovy: "abstract as assert break case catch class continue def default do else enum extends final finally for if implements import in instanceof interface new package private protected public return static super switch this throw throws trait try void while",
  dart: "abstract as async await break case catch class const continue default do else enum extends extension external factory final finally for if implements import in interface is late library mixin new on override part required return static super switch this throw try typedef var void while with yield",
  php: "abstract array as break case catch class const continue declare default do echo else elseif enum extends final finally fn for foreach function global if implements include instanceof interface namespace new private protected public readonly require return static switch throw trait try use while yield",
  ruby: "alias and begin break case class def defined do else elsif end ensure for if in module next not or redo rescue retry return self super then undef unless until when while yield",
  lua: "and break do else elseif end for function goto if in local not or repeat return then until while",
  r: "break else for function if in next repeat return while",
  perl: "do else elsif for foreach given if last local my next our package print require return sub unless use when while",
  shell: "alias break case continue declare do done elif else esac eval exec exit export fi for function if in local readonly return select set shift source then trap unset until while",
  powershell: "begin break catch class continue do dynamicparam else elseif end enum exit filter finally for foreach function if in param process return switch throw trap try until using while",
  batch: "call do echo else endlocal exit for goto if in not set setlocal shift",
  sql: "add all alter and as asc begin between by case check commit constraint count create cross current_date database default delete desc distinct drop else end exists explain foreign from full grant group having in index inner insert into is join key left like limit not offset on or order outer over partition primary references returning right rollback select set table then union unique update using values view when where with",
  graphql: "directive enum extend fragment implements input interface mutation on query scalar schema subscription type union",
  proto: "enum extend extensions import map message oneof option optional package repeated required reserved returns rpc service stream syntax",
  hcl: "data dynamic for if in locals module output provider resource terraform variable",
  docker: "add arg cmd copy entrypoint env expose from healthcheck label maintainer onbuild run shell stopsignal user volume workdir as",
  make: "define else endef endif export ifdef ifeq ifndef ifneq include override unexport",
  cmake: "add_definitions add_executable add_library cmake_minimum_required else elseif endforeach endfunction endif find_package foreach function if include install option project return set target_compile_options target_include_directories target_link_libraries",
  fsharp: "abstract and as async do done elif else end exception finally for fun function if in inherit interface let match member module mutable namespace new of open override rec return static then try type use when while with yield",
  haskell: "case class data deriving do else family forall foreign if import in infix instance let module newtype of qualified then type where",
  elixir: "after alias and case catch cond def defmodule defp do else end fn for if import in not or receive require rescue try unless use when with",
  erlang: "after begin case catch end fun if of receive try when",
  julia: "abstract baremodule begin break catch const continue do else elseif end export finally for function global if import in let local macro module mutable primitive quote return struct try using where while",
  lisp: "def defmacro defn defun do fn if lambda let loop ns quote require setq when",
  vb: "as boolean byref byval call case class const dim do each else elseif end exit for function if imports in integer loop module new next private public return select shared string sub then to while",
  solidity: "address as bool break bytes calldata constant constructor continue contract else enum event external for function if immutable import interface internal mapping memory modifier new payable pragma private public require return returns storage string struct uint uint256 using view while",
  prisma: "datasource enum generator model type",
  mermaid: "classDiagram end erDiagram flowchart gantt graph journey participant pie sequenceDiagram stateDiagram subgraph",
};
const inherited: Record<string, string> = { typescript: "javascript", cpp: "c", objc: "c" };
const types: Record<string, string> = {
  go: "any bool byte comparable complex64 complex128 error float32 float64 int int8 int16 int32 int64 rune string uint uint8 uint16 uint32 uint64 uintptr",
  rust: "bool char f32 f64 i8 i16 i32 i64 i128 isize str u8 u16 u32 u64 u128 usize Option Result String Vec",
  java: "String Object Integer Boolean List Map", python: "bool bytes dict float int list set str tuple",
  swift: "Bool Data Double Float Int String UInt Void", kotlin: "Any Boolean Double Int Long String Unit",
};
const words = (list: string) => new RegExp("\\b(?:" + list.trim().split(/\s+/).join("|") + ")\\b");
const doubleString = /"(?:\\[\s\S]|[^"\\\r\n])*"?/;
const singleString = /'(?:\\[\s\S]|[^'\\\r\n])*'?/;
const number: Rule = ["number", /\b(?:0[xX][\da-fA-F_]+|0[bB][01_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?)(?:[uUlLfF]+)?\b/];
const blockComment: Rule = ["comment", /\/\*[\s\S]*?(?:\*\/|(?![\s\S]))/];
const hashComment: Rule = ["comment", /#[^\r\n]*/];
const cComments: Rule[] = [blockComment, ["comment", /\/\/[^\r\n]*/]];
const cLike = new Set("java go javascript typescript c cpp objc csharp rust swift kotlin scala groovy dart php proto hcl scss solidity prisma jsonc gomod".split(" "));
const hashLike = new Set("python r ruby perl shell powershell docker make cmake graphql hcl php toml yaml ini elixir julia nginx".split(" "));
const insensitive = new Set(["sql", "powershell", "batch", "vb", "docker", "cmake", "http"]);
const key: Rule = ["property", /(?<![\w.$-])[\w.$-]+(?=[ \t]*[:=])/];
const specialized: Record<string, Rule[]> = {
  markdown: [["string", /`+[^`\r\n]*`+/], ["heading", /^ {0,3}#{1,6}[ \t]+[^\r\n]+/], ["property", /\[[^\][\r\n]+\]\([^\s)\r\n]+\)/], ["keyword", /^ {0,3}(?:>|[-+*]|\d+[.)])(?=[ \t])/]],
  diff: [["heading", /^(?:@@|diff |index |--- |\+\+\+ )[^\r\n]*/], ["added", /^\+[^\r\n]*/], ["removed", /^-[^\r\n]*/]],
  log: [["removed", /\b(?:ERROR|FATAL|CRITICAL)\b/], ["keyword", /\bWARN(?:ING)?\b/], ["property", /\b(?:INFO|DEBUG|TRACE)\b/], ["number", /\b\d{4}-\d\d-\d\d(?:[T ]\d\d:\d\d:\d\d)?/]],
  ignore: [["comment", /^#[^\r\n]*/], ["keyword", /^!|\*+/]],
  tex: [["comment", /%[^\r\n]*/], ["keyword", /\\[A-Za-z@]+/]],
  csv: [["string", /"(?:[^"]|"")*(?:"|(?![\s\S]))/], ["property", /,/]],
  tsv: [["property", /\t/]],
  http: [["keyword", /^(?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS|HTTP\/[\d.]+)\b/], key],
  lua: [["comment", /--\[\[[\s\S]*?(?:\]\]|(?![\s\S]))|--[^\r\n]*/], ["string", /\[\[[\s\S]*?(?:\]\]|(?![\s\S]))/]],
  sql: [["comment", /--[^\r\n]*/], blockComment, ["string", /'(?:''|[^'])*(?:'|(?![\s\S]))/]],
  haskell: [["comment", /--[^\r\n]*|\{-[\s\S]*?(?:-\}|(?![\s\S]))/]],
  fsharp: [["comment", /\(\*[\s\S]*?(?:\*\)|(?![\s\S]))|\/\/[^\r\n]*/]],
  powershell: [["comment", /<#[\s\S]*?(?:#>|(?![\s\S]))/]],
  vb: [["comment", /'[^\r\n]*/]], lisp: [["comment", /;[^\r\n]*/]], asm: [["comment", /[;#][^\r\n]*/]],
  erlang: [["comment", /%[^\r\n]*/]], mermaid: [["comment", /%%[^\r\n]*/]], batch: [["comment", /^[ \t]*(?:@?rem\b|::)[^\r\n]*/]],
  json: [["property", /"(?:\\[\s\S]|[^"\\\r\n])*"(?=[ \t\r\n]*:)/]],
  ini: [["heading", /^[ \t]*\[[^\]\r\n]+\]/], ["comment", /;[^\r\n]*/], key],
  toml: [["heading", /^[ \t]*\[{1,2}[^\]\r\n]+\]{1,2}/], key], yaml: [key], css: [blockComment, key], scss: [key],
  make: [["heading", /^[\w.$%/-]+(?=:)/]], nginx: [key],
};

interface Lexer { pattern: RegExp; kinds: FileSyntaxKind[] }
const lexers = new Map<string, Lexer>();
function lexer(syntax: string): Lexer {
  const cached = lexers.get(syntax);
  if (cached) return cached;
  const rules = [...(specialized[syntax === "jsonc" ? "json" : syntax] ?? [])];
  if (cLike.has(syntax)) rules.push(...cComments);
  if (hashLike.has(syntax)) rules.push(hashComment);
  if (!["markdown", "diff", "log", "ignore", "tex"].includes(syntax)) {
    if (["python", "java", "kotlin", "swift", "scala", "groovy"].includes(syntax))
      rules.push(["string", /"""[\s\S]*?(?:"""|(?![\s\S]))/]);
    if (syntax === "python") rules.push(["string", /'''[\s\S]*?(?:'''|(?![\s\S]))/]);
    if (syntax === "go") rules.push(["string", /`[^`]*`?/]);
    if (["javascript", "typescript", "shell"].includes(syntax))
      rules.push(["string", /`(?:\\[\s\S]|[^`\\])*`?/]);
    rules.push(["string", doubleString]);
    if (!["json", "csv", "tsv", "vb"].includes(syntax)) rules.push(["string", singleString]);
    rules.push(number);
  }
  const list = [keywords[syntax], keywords[inherited[syntax]]].filter(Boolean).join(" ");
  if (list) rules.push(["keyword", words(list)]);
  if (types[syntax]) rules.push(["type", words(types[syntax])]);
  if (list || ["json", "jsonc", "yaml", "toml"].includes(syntax))
    rules.push(["keyword", /\b(?:true|false|null|nil|undefined|None|True|False)\b/]);
  const compiled = { pattern: new RegExp(rules.map(([, pattern]) => "(" + pattern.source + ")").join("|"), insensitive.has(syntax) ? "gmi" : "gm"), kinds: rules.map(([kind]) => kind) };
  lexers.set(syntax, compiled);
  return compiled;
}

// In markup, quotes in ordinary prose must never swallow the next tag.
function highlightMarkup(text: string): FileSyntaxSpan[] {
  const spans: FileSyntaxSpan[] = [];
  const tags = /<!--[\s\S]*?(?:-->|(?![\s\S]))|<!\[CDATA\[[\s\S]*?(?:\]\]>|(?![\s\S]))|<[!?/]?[\w:.-]+(?:[^<>"']|"[^"]*"?|'[^']*'?)*>?/g;
  const attributes = /^<[!?/]?[\w:.-]+|"[^"]*"?|'[^']*'?|(?<![\w:.-])[\w:.-]+(?=[\t\r\n ]*=)/g;
  for (const tag of text.matchAll(tags)) {
    const raw = tag[0], start = tag.index!;
    if (raw.startsWith("<!--") || raw.startsWith("<![CDATA[")) {
      spans.push({ start, end: start + raw.length, kind: raw.startsWith("<!--") ? "comment" : "string" });
    } else {
      for (const part of raw.matchAll(attributes)) {
        const offset = start + part.index!;
        const kind = part.index === 0 ? "keyword" : /^["']/.test(part[0]) ? "string" : "property";
        spans.push({ start: offset, end: offset + part[0].length, kind });
        if (spans.length >= maxSpans) return spans;
      }
    }
    if (spans.length >= maxSpans) break;
  }
  return spans;
}

const maxSpans = 4096;

export function highlightFileSource(syntax: string, text: string): FileSyntaxSpan[] {
  if (syntax === "markup") return highlightMarkup(text);
  if (!text || syntax === "text" || !(syntax === "jsonc" || syntax in specialized || syntax in keywords)) return [];
  const { pattern, kinds } = lexer(syntax);
  const spans: FileSyntaxSpan[] = [];
  for (const match of text.matchAll(pattern)) {
    const kind = kinds[match.slice(1).findIndex(value => value !== undefined)];
    spans.push({ start: match.index!, end: match.index! + match[0].length, kind });
    // A minified or delimiter-heavy file is still readable beyond this point.
    if (spans.length === maxSpans) break;
  }
  return spans;
}
