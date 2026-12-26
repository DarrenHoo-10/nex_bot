use core_domain::legacy_digest::{
    JsValue, Locale, canonical, canonical_with_locale, hash, json_stringify,
};
use serde::Deserialize;
use serde_json::Value;

const FIXTURE: &str = include_str!("fixtures/legacy-digest.jsonl");

#[derive(Deserialize)]
struct Metadata {
    count: usize,
    raw: [String; 2],
}

#[derive(Deserialize)]
struct Case {
    name: String,
    input: String,
    overrides: Vec<Override>,
    #[serde(flatten)]
    ordered: Expected,
    map: Option<Expected>,
    stringify: Option<[String; 2]>,
}

#[derive(Deserialize)]
struct Expected {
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
fn node_preimages_and_digests() {
    let mut lines = FIXTURE.lines();
    let meta: Metadata = serde_json::from_str(lines.next().unwrap()).unwrap();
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
    assert!(cases.iter().any(|c| c.ordered.en != c.ordered.zh));
    assert!(cases.iter().any(|c| c.map.is_some()));
    for case in &cases {
        let name = &case.name;
        let js = ordered(case);
        check(
            name,
            "canonical(en-US)",
            js.canonical(Locale::EnUs),
            &case.ordered.en,
        );
        check(
            name,
            "canonical(zh-CN)",
            js.canonical(Locale::ZhCn),
            &case.ordered.zh,
        );
        check(name, "JSON.stringify", json_stringify(&js), &case.stringify);

        if case.overrides.is_empty() {
            let plain: Value = serde_json::from_str(&case.input).unwrap();
            // Verify against the old helper given the same key order that
            // survived parsing. The ordered input above always uses the original.
            let expected = case.map.as_ref().unwrap_or(&case.ordered);
            check(name, "Value default", Some(canonical(&plain)), &expected.en);
            check(
                name,
                "Value zh-CN",
                Some(canonical_with_locale(&plain, Locale::ZhCn)),
                &expected.zh,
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
