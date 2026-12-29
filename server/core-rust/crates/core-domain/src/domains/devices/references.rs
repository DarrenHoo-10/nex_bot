use regex::Regex;
use serde_json::Value;
use std::{collections::BTreeSet, sync::LazyLock};

/// Legacy arguments may contain templates or plain references in either
/// object keys or values. Check the ASCII boundaries after decoding JSON.
pub fn device_secret_refs(args: &Value) -> BTreeSet<(String, String)> {
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(sec_[a-z2-7]{12})\.([a-z][a-z0-9_]{0,31})").expect("device secret reference")
    });
    let mut refs = BTreeSet::new();
    let mut scan = |text: &str| {
        let word = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
        for m in REFERENCE.captures_iter(text) {
            let span = m.get(0).expect("complete reference").range();
            if span.start > 0 && word(text.as_bytes()[span.start - 1])
                || span.end < text.len() && word(text.as_bytes()[span.end])
            {
                continue;
            }
            refs.insert((m[1].to_owned(), m[2].to_owned()));
        }
    };
    let mut todo = vec![args];
    while let Some(value) = todo.pop() {
        match value {
            Value::String(s) => scan(s),
            Value::Array(a) => todo.extend(a),
            Value::Object(m) => {
                for (key, value) in m {
                    scan(key);
                    todo.push(value);
                }
            }
            _ => {}
        }
    }
    refs
}

#[test]
fn references_match_decoded_keys_templates_and_boundaries() {
    let refs = device_secret_refs(&serde_json::json!({
        "sec_abcdefghijkl.name": ["{{secret:sec_abcdefghijkl.text}}", "sec_abcdefghijkl.name"],
        "other":"xsec_abcdefghijkl.invalid sec_abcdefghijkl.foo__________________________________"
    }));
    assert_eq!(
        refs.into_iter().map(|(_, f)| f).collect::<Vec<_>>(),
        ["name", "text"]
    );
}
