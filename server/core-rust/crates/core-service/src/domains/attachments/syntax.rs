//! Keep the original alternative order. ECMAScript patterns on UTF-16 code
//! units preserve JS word boundaries, multiline anchors and DOM offsets.
use regress::Regex;
use serde_json::{Value, json};
use std::sync::{LazyLock, OnceLock};

const MAX_SPANS: usize = 4096;
type Rule = (&'static str, &'static str);
const NUMBER: Rule = (
    "number",
    r###"\b(?:0[xX][\da-fA-F_]+|0[bB][01_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d+)?)(?:[uUlLfF]+)?\b"###,
);
const BLOCKCOMMENT: Rule = ("comment", r###"\/\*[\s\S]*?(?:\*\/|(?![\s\S]))"###);
const HASHCOMMENT: Rule = ("comment", r###"#[^\r\n]*"###);
const KEY: Rule = ("property", r###"(?<![\w.$-])[\w.$-]+(?=[ \t]*[:=])"###);
const DOUBLESTRING: Rule = ("string", r###""(?:\\[\s\S]|[^"\\\r\n])*"?"###);
const SINGLESTRING: Rule = ("string", r###"'(?:\\[\s\S]|[^'\\\r\n])*'?"###);
static TAGS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r###"<!--[\s\S]*?(?:-->|(?![\s\S]))|<!\[CDATA\[[\s\S]*?(?:\]\]>|(?![\s\S]))|<[!?/]?[\w:.-]+(?:[^<>"']|"[^"]*"?|'[^']*'?)*>?"###).expect("markup tags")
});
static ATTRIBUTES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r###"^<[!?/]?[\w:.-]+|"[^"]*"?|'[^']*'?|(?<![\w:.-])[\w:.-]+(?=[\t\r\n ]*=)"###)
        .expect("markup attributes")
});
fn keywords(syntax: &str) -> &'static str {
    match syntax {
        "java" => {
            "abstract assert boolean break byte case catch char class continue default do double else enum exports extends final finally float for if implements import instanceof int interface long module native new package permits private protected public record requires return sealed short static strictfp super switch synchronized this throw throws transient try var void volatile while yield"
        }
        "go" => {
            "break case chan const continue default defer else fallthrough for func go goto if import interface map package range return select struct switch type var"
        }
        "gomod" => "go module require replace retract exclude toolchain tool use",
        "javascript" => {
            "as async await break case catch class const continue debugger default delete do else export extends finally for from function get if import in instanceof let new of return set static super switch this throw try typeof var void while with yield"
        }
        "typescript" => {
            "abstract any asserts bigint boolean constructor declare enum implements infer interface is keyof module namespace never number override private protected public readonly satisfies string symbol type unknown using"
        }
        "c" => {
            "auto break case char const continue default do double else enum extern float for goto if inline int long register restrict return short signed sizeof static struct switch typedef union unsigned void volatile while"
        }
        "cpp" => {
            "alignas alignof bool catch class concept constexpr consteval decltype delete explicit export friend namespace new noexcept operator override private protected public requires template this throw try typename using virtual"
        }
        "csharp" => {
            "abstract as async await base bool break byte case catch char class const continue decimal default delegate do double else enum event explicit extern finally fixed float for foreach from get if implicit in init int interface internal is lock long namespace new object operator out override params partial private protected public readonly record ref required return sealed set short static string struct switch this throw try typeof uint ulong unchecked unsafe ushort using var virtual void where while yield"
        }
        "objc" => {
            "autoreleasepool class dynamic end implementation interface nonatomic property protocol selector self super synthesize"
        }
        "rust" => {
            "as async await break const continue crate dyn else enum extern fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait type unsafe use where while"
        }
        "python" => {
            "and as assert async await break case class continue def del elif else except finally for from global if import in is lambda match nonlocal not or pass raise return try while with yield"
        }
        "swift" => {
            "actor any as associatedtype async await break case catch class continue default defer deinit do else enum extension fallthrough fileprivate final for func guard if import in init inout internal is let nonisolated open operator override private protocol public repeat return self Self some static struct subscript super switch throw throws try typealias var where while"
        }
        "kotlin" => {
            "abstract actual annotation as break by catch class companion const constructor continue data delegate do else enum expect external final finally for fun get if import in infix init inline inner interface internal is lateinit object open operator out override package private protected public return sealed set super suspend this throw try typealias val var when where while"
        }
        "scala" => {
            "abstract case catch class def do else enum export extends final finally for given if implicit import lazy match new object override package private protected return sealed then throw trait try type val var while with yield"
        }
        "groovy" => {
            "abstract as assert break case catch class continue def default do else enum extends final finally for if implements import in instanceof interface new package private protected public return static super switch this throw throws trait try void while"
        }
        "dart" => {
            "abstract as async await break case catch class const continue default do else enum extends extension external factory final finally for if implements import in interface is late library mixin new on override part required return static super switch this throw try typedef var void while with yield"
        }
        "php" => {
            "abstract array as break case catch class const continue declare default do echo else elseif enum extends final finally fn for foreach function global if implements include instanceof interface namespace new private protected public readonly require return static switch throw trait try use while yield"
        }
        "ruby" => {
            "alias and begin break case class def defined do else elsif end ensure for if in module next not or redo rescue retry return self super then undef unless until when while yield"
        }
        "lua" => {
            "and break do else elseif end for function goto if in local not or repeat return then until while"
        }
        "r" => "break else for function if in next repeat return while",
        "perl" => {
            "do else elsif for foreach given if last local my next our package print require return sub unless use when while"
        }
        "shell" => {
            "alias break case continue declare do done elif else esac eval exec exit export fi for function if in local readonly return select set shift source then trap unset until while"
        }
        "powershell" => {
            "begin break catch class continue do dynamicparam else elseif end enum exit filter finally for foreach function if in param process return switch throw trap try until using while"
        }
        "batch" => "call do echo else endlocal exit for goto if in not set setlocal shift",
        "sql" => {
            "add all alter and as asc begin between by case check commit constraint count create cross current_date database default delete desc distinct drop else end exists explain foreign from full grant group having in index inner insert into is join key left like limit not offset on or order outer over partition primary references returning right rollback select set table then union unique update using values view when where with"
        }
        "graphql" => {
            "directive enum extend fragment implements input interface mutation on query scalar schema subscription type union"
        }
        "proto" => {
            "enum extend extensions import map message oneof option optional package repeated required reserved returns rpc service stream syntax"
        }
        "hcl" => "data dynamic for if in locals module output provider resource terraform variable",
        "docker" => {
            "add arg cmd copy entrypoint env expose from healthcheck label maintainer onbuild run shell stopsignal user volume workdir as"
        }
        "make" => {
            "define else endef endif export ifdef ifeq ifndef ifneq include override unexport"
        }
        "cmake" => {
            "add_definitions add_executable add_library cmake_minimum_required else elseif endforeach endfunction endif find_package foreach function if include install option project return set target_compile_options target_include_directories target_link_libraries"
        }
        "fsharp" => {
            "abstract and as async do done elif else end exception finally for fun function if in inherit interface let match member module mutable namespace new of open override rec return static then try type use when while with yield"
        }
        "haskell" => {
            "case class data deriving do else family forall foreign if import in infix instance let module newtype of qualified then type where"
        }
        "elixir" => {
            "after alias and case catch cond def defmodule defp do else end fn for if import in not or receive require rescue try unless use when with"
        }
        "erlang" => "after begin case catch end fun if of receive try when",
        "julia" => {
            "abstract baremodule begin break catch const continue do else elseif end export finally for function global if import in let local macro module mutable primitive quote return struct try using where while"
        }
        "lisp" => "def defmacro defn defun do fn if lambda let loop ns quote require setq when",
        "vb" => {
            "as boolean byref byval call case class const dim do each else elseif end exit for function if imports in integer loop module new next private public return select shared string sub then to while"
        }
        "solidity" => {
            "address as bool break bytes calldata constant constructor continue contract else enum event external for function if immutable import interface internal mapping memory modifier new payable pragma private public require return returns storage string struct uint uint256 using view while"
        }
        "prisma" => "datasource enum generator model type",
        "mermaid" => {
            "classDiagram end erDiagram flowchart gantt graph journey participant pie sequenceDiagram stateDiagram subgraph"
        }
        _ => "",
    }
}
fn types(syntax: &str) -> &'static str {
    match syntax {
        "go" => {
            "any bool byte comparable complex64 complex128 error float32 float64 int int8 int16 int32 int64 rune string uint uint8 uint16 uint32 uint64 uintptr"
        }
        "rust" => {
            "bool char f32 f64 i8 i16 i32 i64 i128 isize str u8 u16 u32 u64 u128 usize Option Result String Vec"
        }
        "java" => "String Object Integer Boolean List Map",
        "python" => "bool bytes dict float int list set str tuple",
        "swift" => "Bool Data Double Float Int String UInt Void",
        "kotlin" => "Any Boolean Double Int Long String Unit",
        _ => "",
    }
}
fn specialized(syntax: &str) -> &'static [Rule] {
    match syntax {
        "markdown" => &[
            ("string", r###"`+[^`\r\n]*`+"###),
            ("heading", r###"^ {0,3}#{1,6}[ \t]+[^\r\n]+"###),
            ("property", r###"\[[^\][\r\n]+\]\([^\s)\r\n]+\)"###),
            ("keyword", r###"^ {0,3}(?:>|[-+*]|\d+[.)])(?=[ \t])"###),
        ],
        "diff" => &[
            (
                "heading",
                r###"^(?:@@|diff |index |--- |\+\+\+ )[^\r\n]*"###,
            ),
            ("added", r###"^\+[^\r\n]*"###),
            ("removed", r###"^-[^\r\n]*"###),
        ],
        "log" => &[
            ("removed", r###"\b(?:ERROR|FATAL|CRITICAL)\b"###),
            ("keyword", r###"\bWARN(?:ING)?\b"###),
            ("property", r###"\b(?:INFO|DEBUG|TRACE)\b"###),
            ("number", r###"\b\d{4}-\d\d-\d\d(?:[T ]\d\d:\d\d:\d\d)?"###),
        ],
        "ignore" => &[
            ("comment", r###"^#[^\r\n]*"###),
            ("keyword", r###"^!|\*+"###),
        ],
        "tex" => &[
            ("comment", r###"%[^\r\n]*"###),
            ("keyword", r###"\\[A-Za-z@]+"###),
        ],
        "csv" => &[
            ("string", r###""(?:[^"]|"")*(?:"|(?![\s\S]))"###),
            ("property", r###","###),
        ],
        "tsv" => &[("property", r###"\t"###)],
        "http" => &[
            (
                "keyword",
                r###"^(?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS|HTTP\/[\d.]+)\b"###,
            ),
            KEY,
        ],
        "lua" => &[
            (
                "comment",
                r###"--\[\[[\s\S]*?(?:\]\]|(?![\s\S]))|--[^\r\n]*"###,
            ),
            ("string", r###"\[\[[\s\S]*?(?:\]\]|(?![\s\S]))"###),
        ],
        "sql" => &[
            ("comment", r###"--[^\r\n]*"###),
            BLOCKCOMMENT,
            ("string", r###"'(?:''|[^'])*(?:'|(?![\s\S]))"###),
        ],
        "haskell" => &[("comment", r###"--[^\r\n]*|\{-[\s\S]*?(?:-\}|(?![\s\S]))"###)],
        "fsharp" => &[(
            "comment",
            r###"\(\*[\s\S]*?(?:\*\)|(?![\s\S]))|\/\/[^\r\n]*"###,
        )],
        "powershell" => &[("comment", r###"<#[\s\S]*?(?:#>|(?![\s\S]))"###)],
        "vb" => &[("comment", r###"'[^\r\n]*"###)],
        "lisp" => &[("comment", r###";[^\r\n]*"###)],
        "asm" => &[("comment", r###"[;#][^\r\n]*"###)],
        "erlang" => &[("comment", r###"%[^\r\n]*"###)],
        "mermaid" => &[("comment", r###"%%[^\r\n]*"###)],
        "batch" => &[("comment", r###"^[ \t]*(?:@?rem\b|::)[^\r\n]*"###)],
        "json" => &[(
            "property",
            r###""(?:\\[\s\S]|[^"\\\r\n])*"(?=[ \t\r\n]*:)"###,
        )],
        "ini" => &[
            ("heading", r###"^[ \t]*\[[^\]\r\n]+\]"###),
            ("comment", r###";[^\r\n]*"###),
            KEY,
        ],
        "toml" => &[("heading", r###"^[ \t]*\[{1,2}[^\]\r\n]+\]{1,2}"###), KEY],
        "yaml" => &[KEY],
        "css" => &[BLOCKCOMMENT, KEY],
        "scss" => &[KEY],
        "make" => &[("heading", r###"^[\w.$%/-]+(?=:)"###)],
        "nginx" => &[KEY],
        _ => &[],
    }
}
struct Lexer {
    pattern: Regex,
    kinds: Vec<&'static str>,
}
fn words(list: &str) -> String {
    format!(
        r"\b(?:{})\b",
        list.split_ascii_whitespace().collect::<Vec<_>>().join("|")
    )
}
fn lexer(syntax: &str) -> Option<Lexer> {
    let inherited = match syntax {
        "typescript" => "javascript",
        "cpp" | "objc" => "c",
        _ => "",
    };
    let list = format!("{} {}", keywords(syntax), keywords(inherited));
    let mut rules = specialized(if syntax == "jsonc" { "json" } else { syntax }).to_vec();
    if list.trim().is_empty() && rules.is_empty() {
        return None;
    }
    if matches!(
        syntax,
        "java"
            | "go"
            | "javascript"
            | "typescript"
            | "c"
            | "cpp"
            | "objc"
            | "csharp"
            | "rust"
            | "swift"
            | "kotlin"
            | "scala"
            | "groovy"
            | "dart"
            | "php"
            | "proto"
            | "hcl"
            | "scss"
            | "solidity"
            | "prisma"
            | "jsonc"
            | "gomod"
    ) {
        rules.extend([BLOCKCOMMENT, ("comment", r"//[^\r\n]*")])
    }
    if matches!(
        syntax,
        "python"
            | "r"
            | "ruby"
            | "perl"
            | "shell"
            | "powershell"
            | "docker"
            | "make"
            | "cmake"
            | "graphql"
            | "hcl"
            | "php"
            | "toml"
            | "yaml"
            | "ini"
            | "elixir"
            | "julia"
            | "nginx"
    ) {
        rules.push(HASHCOMMENT)
    }
    if !matches!(syntax, "markdown" | "diff" | "log" | "ignore" | "tex") {
        if matches!(
            syntax,
            "python" | "java" | "kotlin" | "swift" | "scala" | "groovy"
        ) {
            rules.push(("string", r#""""[\s\S]*?(?:"""|(?![\s\S]))"#))
        }
        if syntax == "python" {
            rules.push(("string", r"'''[\s\S]*?(?:'''|(?![\s\S]))"))
        }
        if syntax == "go" {
            rules.push(("string", r"`[^`]*`?"))
        }
        if matches!(syntax, "javascript" | "typescript" | "shell") {
            rules.push(("string", r"`(?:\\[\s\S]|[^`\\])*`?"))
        }
        rules.push(DOUBLESTRING);
        if !matches!(syntax, "json" | "csv" | "tsv" | "vb") {
            rules.push(SINGLESTRING)
        }
        rules.push(NUMBER)
    }
    let (mut kinds, mut patterns): (Vec<_>, Vec<_>) = rules
        .into_iter()
        .map(|(kind, pattern)| (kind, pattern.to_owned()))
        .unzip();
    if !list.trim().is_empty() {
        kinds.push("keyword");
        patterns.push(words(&list))
    }
    if !types(syntax).is_empty() {
        kinds.push("type");
        patterns.push(words(types(syntax)))
    }
    if !list.trim().is_empty() || matches!(syntax, "json" | "jsonc" | "yaml" | "toml") {
        kinds.push("keyword");
        patterns.push(words("true false null nil undefined None True False"))
    }
    let flags = if matches!(
        syntax,
        "sql" | "powershell" | "batch" | "vb" | "docker" | "cmake" | "http"
    ) {
        "mi"
    } else {
        "m"
    };
    let pattern = Regex::with_flags(&format!("({})", patterns.join(")|(")), flags)
        .expect("static preview expressions");
    Some(Lexer { pattern, kinds })
}
fn markup(text: &[u16]) -> Value {
    let mut spans = vec![];
    for tag in TAGS.find_from_ucs2(text, 0) {
        let start = tag.range.start;
        let raw = &text[tag.range.clone()];
        let comment = raw.starts_with(&[60, 33, 45, 45]);
        if comment || raw.starts_with(&[60, 33, 91, 67, 68, 65, 84, 65, 91]) {
            spans.push(json!({"start":start,"end":tag.range.end,"kind":if comment{"comment"}else{"string"}}));
        } else {
            for attr in ATTRIBUTES.find_from_ucs2(raw, 0) {
                let kind = if attr.range.start == 0 {
                    "keyword"
                } else if matches!(raw[attr.range.start], 34 | 39) {
                    "string"
                } else {
                    "property"
                };
                spans.push(
                    json!({"start":start+attr.range.start,"end":start+attr.range.end,"kind":kind}),
                );
                if spans.len() == MAX_SPANS {
                    return Value::Array(spans);
                }
            }
        }
        if spans.len() >= MAX_SPANS {
            break;
        }
    }
    Value::Array(spans)
}
type Lexers = std::collections::HashMap<&'static str, OnceLock<Option<Lexer>>>;
pub(super) fn highlights(syntax: &str, source: &str) -> Value {
    if source.is_empty() || syntax == "text" {
        return json!([]);
    }
    let text = source.encode_utf16().collect::<Vec<_>>();
    if syntax == "markup" {
        return markup(&text);
    }
    // Cache only catalog entries, never arbitrary names from user input.
    static LEXERS: LazyLock<Lexers> = LazyLock::new(|| {
        super::preview::CATALOG["formats"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f["syntax"].as_str())
            .map(|name| (name, OnceLock::new()))
            .collect()
    });
    let Some(Some(lexer)) = LEXERS
        .get(syntax)
        .map(|cell| cell.get_or_init(|| lexer(syntax)))
    else {
        return json!([]);
    };
    Value::Array(
        lexer
            .pattern
            .find_from_ucs2(&text, 0)
            .take(MAX_SPANS)
            .filter_map(|m| {
                let index = m.captures.iter().position(Option::is_some)?;
                Some(json!({"start":m.range.start,"end":m.range.end,"kind":lexer.kinds[index]}))
            })
            .collect(),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn node_parity() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../../../../fixtures/D14/highlights.json"))
                .unwrap();
        for format in super::super::preview::CATALOG["formats"]
            .as_array()
            .unwrap()
        {
            assert!(cases.iter().any(|c| c["syntax"] == format["syntax"]))
        }
        for c in cases {
            let syntax = c["syntax"].as_str().unwrap();
            let actual = highlights(syntax, c["source"].as_str().unwrap());
            assert_eq!(actual, c["spans"], "{syntax}");
        }
    }
    #[test]
    fn preserves_cap_and_unknown_fallback() {
        assert_eq!(
            highlights("csv", &",".repeat(5000))
                .as_array()
                .unwrap()
                .len(),
            MAX_SPANS
        );
        assert_eq!(highlights("other", "if 1"), json!([]));
    }
}
