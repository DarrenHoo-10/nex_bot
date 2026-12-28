use core_domain::legacy_digest::{
    JsValue, Locale, canonical, canonical_with_locale, has_non_ascii_sort_keys, hash,
    json_stringify, json_stringify_pretty,
};
use serde::Deserialize;
use serde_json::Value;

const FIXTURE: &str = include_str!("fixtures/legacy-digest.jsonl");

#[derive(Deserialize)]
struct Preview {
    origin: String,
    content: String,
    formatted: Option<String>,
    revision: String,
}

#[derive(Deserialize)]
struct Metadata {
    icu: String,
    cldr: String,
    previews: Vec<Preview>,
    count: usize,
    raw: [String; 2],
}

#[derive(Deserialize)]
struct Case {
    name: String,
    input: String,
    overrides: Vec<Override>,
    stringify: Option<[String; 2]>,
    pretty: Option<[String; 2]>,
    en: Option<[String; 2]>,
    zh: Option<[String; 2]>,
}

#[derive(Deserialize)]
struct Override {
    path: Vec<Value>,
    kind: String,
}

// Some preimages are built by TS after JSON.parse, e.g. memory-privacy's
// {botId, document: undefined, query}. Reconstruct them before encoding.
fn ordered(case: &Case) -> JsValue {
    let mut value: JsValue = serde_json::from_str(&case.input).unwrap();
    for item in &case.overrides {
        let mut node = &mut value;
        for key in &item.path {
            node = match (node, key) {
                (JsValue::Object(map), Value::String(k)) => map.get_mut(k).unwrap(),
                (JsValue::Array(a), Value::Number(i)) => &mut a[i.as_u64().unwrap() as usize],
                _ => panic!("bad override in {}", case.name),
            };
        }
        *node = match item.kind.as_str() {
            "undefined" => JsValue::Undefined,
            "nan" => JsValue::Number(f64::NAN),
            "infinity" => JsValue::Number(f64::INFINITY),
            "negativeInfinity" => JsValue::Number(f64::NEG_INFINITY),
            _ => panic!("bad kind in {}", case.name),
        };
    }
    value
}

fn check(name: &str, method: &str, text: Option<String>, expected: &Option<[String; 2]>) {
    let actual = text.map(|s| {
        let digest = hash(&s);
        [s, digest]
    });
    assert_eq!(&actual, expected, "{name} using {method}");
}

#[test]
fn value_preserves_insertion_order_for_collation_ties() {
    let raw = r#"{"é":1,"e\u0301":2}"#;
    let value: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(
        value.as_object().unwrap().keys().next().unwrap(),
        "é",
        "legacy digests require serde_json/preserve_order"
    );
    assert_eq!(canonical(&value), "{\"é\":1,\"e\u{301}\":2}");
}

#[test]
fn node_ascii_key_preimages_and_digests() {
    let mut lines = FIXTURE.lines();
    let meta: Metadata = serde_json::from_str(lines.next().unwrap()).unwrap();
    // Node 24.18 fixtures. The deployed service ran ICU 77.1 / CLDR 47.
    assert_eq!(meta.icu, "78.3");
    assert_eq!(meta.cldr, "48.0");
    let [text, expected] = meta.raw;
    assert_eq!(hash(&text), expected);

    let cases: Vec<Case> = lines.map(|s| serde_json::from_str(s).unwrap()).collect();
    assert_eq!(cases.len(), meta.count);
    assert!(
        cases
            .iter()
            .filter(|c| c.name.starts_with("nested-"))
            .count()
            >= 200
    );
    assert!(cases.iter().all(|c| c.en == c.zh));
    for case in &cases {
        let name = &case.name;
        let plain: Value = serde_json::from_str(&case.input).unwrap();
        assert!(!has_non_ascii_sort_keys(&plain), "{name}");
        let js = ordered(case);
        check(
            name,
            "canonical(en-US)",
            js.canonical(Locale::EnUs),
            &case.en,
        );
        check(
            name,
            "canonical(zh-CN)",
            js.canonical(Locale::ZhCn),
            &case.zh,
        );
        check(name, "JSON.stringify", json_stringify(&js), &case.stringify);

        check(
            name,
            "JSON.stringify(_, null, 2)",
            json_stringify_pretty(&js),
            &case.pretty,
        );

        if case.overrides.is_empty() {
            check(name, "Value default", Some(canonical(&plain)), &case.en);
            check(
                name,
                "Value zh-CN",
                Some(canonical_with_locale(&plain, Locale::ZhCn)),
                &case.zh,
            );
        }
    }
}

#[test]
fn invalid_scalars_and_overflow_are_rejected_at_the_json_boundary() {
    for input in [r#""\ud800""#, r#"{"\udc00":1}"#, "1e400", "-1e400"] {
        assert!(serde_json::from_str::<JsValue>(input).is_err(), "{input}");
        assert!(serde_json::from_str::<Value>(input).is_err(), "{input}");
    }
}

#[test]
fn file_preview_uses_pretty_text_inside_a_compact_revision_tuple() {
    let meta: Metadata = serde_json::from_str(FIXTURE.lines().next().unwrap()).unwrap();
    assert!(meta.previews.iter().any(|p| p.formatted.is_some()));
    assert!(meta.previews.iter().any(|p| p.formatted.is_none()));
    for preview in meta.previews {
        // Eligibility belongs to file-preview.ts. The Node fixture executes
        // its original gate, including the "only whitespace changed" rule.
        let formatted = if let Some(expected) = preview.formatted {
            let input = serde_json::from_str(&preview.content).unwrap();
            let actual = json_stringify_pretty(&input).unwrap();
            assert_eq!(actual, expected);
            JsValue::String(actual)
        } else {
            JsValue::Undefined
        };
        let tuple = JsValue::Array(vec![
            JsValue::String(preview.origin),
            JsValue::String(preview.content),
            formatted,
        ]);
        assert_eq!(hash(&json_stringify(&tuple).unwrap()), preview.revision);
    }
}

#[test]
fn detects_non_ascii_sort_keys_in_the_same_object_at_any_depth() {
    for raw in [
        r#"{"one":[{"a":1,"\u56fd":2}]}"#,
        r#"[{"only":{"🙂":null,"":false}}]"#,
        r#"{"x":null,"y":[{"国":1,"最":2}]}"#,
        r#"{"a":1,"e\u0301":2}"#,
    ] {
        assert!(has_non_ascii_sort_keys(&serde_json::from_str(raw).unwrap()));
    }
    for raw in [
        r#"[null,true,1,{},[]]"#,
        r#"{"a":"中文","b":"😀"}"#,
        r#"{"a":"{\"最\":1,\"国\":2}","b":1}"#,
        r#"[{"中":1},{"文":2}]"#,
        r#"{"中":{"文":1}}"#,
        r#"{"中":1,"\u4e2d":2}"#,
    ] {
        assert!(!has_non_ascii_sort_keys(
            &serde_json::from_str(raw).unwrap()
        ));
    }
}

#[test]
fn known_non_ascii_differences_are_outside_node_compatibility() {
    use Locale::{EnUs, ZhCn};
    // Each pair is in legacy Node order. These two-key objects sort in
    // the opposite order in the pinned Rust data. A change is a migration.
    for (locale, first, second) in [
        (EnUs, "最", "国"),
        (EnUs, "最", "大"),
        (EnUs, "级", "索"),
        (EnUs, "红", "素"),
        (EnUs, "义", "为"),
        (EnUs, "语", "警"),
        (EnUs, "𠀀", "中"),
        (EnUs, "龦", "龥"),
        (ZhCn, "时", "匙"),        // Node ICU 78.3 vs CLDR 49
        (EnUs, "😀", "\u{1fadd}"), // Unassigned in both ICU 77.1 and 78.3
        (ZhCn, "😀", "\u{1fadd}"),
        // The ICU 77.1 order is from the review. ICU 78.3 already agrees
        // with Rust for this Unicode 17 emoji.
        (EnUs, "😀", "\u{1faea}"),
        (ZhCn, "😀", "\u{1faea}"),
    ] {
        let legacy = format!(r#"{{"{first}":1,"{second}":2}}"#);
        let rust = format!(r#"{{"{second}":2,"{first}":1}}"#);
        for raw in [&legacy, &rust] {
            let input: Value = serde_json::from_str(raw).unwrap();
            assert!(has_non_ascii_sort_keys(&input));
            let actual = canonical_with_locale(&input, locale);
            assert_eq!(actual, rust, "{locale:?}");
            assert_ne!(hash(&actual), hash(&legacy));
            let js: JsValue = serde_json::from_str(raw).unwrap();
            assert_eq!(js.canonical(locale).unwrap(), rust);
            assert_eq!(json_stringify(&js).unwrap(), *raw);
        }
    }
}
