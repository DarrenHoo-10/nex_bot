//! Compatibility with personal-os/store.ts. The caller selects the preimage:
//! raw text, canonical(value), or JSON.stringify(value). Never canonicalize
//! a signature or replace a domain's existing pre-processing with this module.
//!
//! For supported inputs, the default canonical form matches the legacy service
//! byte for byte when **all object keys are ASCII**. String values may contain
//! any Unicode scalar. For non-ASCII keys only Rust stability is guaranteed
//! with the pinned locale and ICU4X versions. Production used Node ICU 77.1
//! (en-US). The Node fixtures use ICU 78.3. Neither uses our exact Han and
//! emoji weights. Check [has_non_ascii_sort_keys] on old digest inputs.
//!
//! The workspace enables serde_json/preserve_order. Use `hash(&canonical(&value))`
//! on the original JSON. Use JsValue for explicit undefined or JSON.stringify.
//!
//! ```
//! use core_domain::legacy_digest::{JsValue, Locale, json_stringify};
//!
//! let input: JsValue = serde_json::from_str(r#"{"z":1.0,"2":0,"a":-0}"#)?;
//! assert_eq!(input.canonical(Locale::EnUs).as_deref(), Some(r#"{"2":0,"a":0,"z":1}"#));
//! assert_eq!(json_stringify(&input).as_deref(), Some(r#"{"2":0,"z":1,"a":0}"#));
//! # Ok::<(), serde_json::Error>(())
//! ```

use crate::access::RequestHash;
use icu_collator::{Collator, CollatorBorrowed};
use icu_locale_core::locale;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::Value;
use std::sync::LazyLock;

/// The locale is explicit. Data versions also affect the persisted digest.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Locale {
    #[default]
    EnUs,
    ZhCn,
}

impl Locale {
    fn collator(self) -> &'static CollatorBorrowed<'static> {
        // The two locales and the data are compiled in. A missing data table
        // is a packaging error; never fall back to a different key order.
        static EN: LazyLock<CollatorBorrowed<'static>> = LazyLock::new(|| {
            Collator::try_new(locale!("en-US").into(), Default::default())
                .expect("compiled en-US collation data")
        });
        static ZH: LazyLock<CollatorBorrowed<'static>> = LazyLock::new(|| {
            Collator::try_new(locale!("zh-CN").into(), Default::default())
                .expect("compiled zh-CN collation data")
        });
        match self {
            Self::EnUs => &EN,
            Self::ZhCn => &ZH,
        }
    }
}

/// SHA-256 of the UTF-8 text exactly as supplied, in lowercase hexadecimal.
pub fn hash(text: &str) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut hex = String::with_capacity(64);
    for &byte in RequestHash::of(text.as_bytes()).bytes() {
        hex.push(HEX[usize::from(byte >> 4)] as char);
        hex.push(HEX[usize::from(byte & 15)] as char);
    }
    hex
}

/// Flag an old digest input if any one object has at least two distinct keys
/// and a non-ASCII key. Arrays don't compare their elements. Look inside
/// them, and inside single-key wrappers, without inspecting string contents.
///
/// ```
/// use core_domain::legacy_digest::has_non_ascii_sort_keys;
/// use serde_json::json;
/// assert!(has_non_ascii_sort_keys(&json!({"args": [{"a": 1, "国": 2}]})));
/// assert!(!has_non_ascii_sort_keys(&json!([{"国": 1}, {"a": "国", "b": 2}])));
/// ```
pub fn has_non_ascii_sort_keys(value: &Value) -> bool {
    match value {
        Value::Object(fields) => {
            (fields.len() > 1 && fields.keys().any(|k| !k.is_ascii()))
                || fields.values().any(has_non_ascii_sort_keys)
        }
        Value::Array(items) => items.iter().any(has_non_ascii_sort_keys),
        _ => false,
    }
}

/// English default, independent of the host locale. Parse Value from the
/// original JSON with preserve_order so distinct keys that compare equal
/// (such as é and e + U+0301) keep their insertion order. JSONB loses it.
pub fn canonical(value: &Value) -> String {
    canonical_with_locale(value, Locale::default())
}

/// As with [canonical], the order of collation ties is the map's iteration
/// order. Use [JsValue::canonical] for explicit undefined values.
pub fn canonical_with_locale(value: &Value, locale: Locale) -> String {
    let mut out = String::new();
    Node::Json(value).write(&mut out, Format::Canonical(locale));
    out
}

/// Deserialize the original JSON directly into this type for insertion order.
/// Undefined must be set explicitly by the caller; it is not JSON null.
/// A JSON object with duplicate names keeps the first position and last value.
/// Numbers round to JS binary64, including integers outside the safe range.
/// JSON with lone UTF-16 surrogates or numeric overflow fails to deserialize.
/// JS objects with custom toJSON, BigInt, cycles and functions are unsupported.
///
/// ```
/// use core_domain::legacy_digest::{JsValue, Locale, json_stringify};
///
/// let selector = JsValue::Object([
///     ("botId".into(), JsValue::String("b".into())),
///     ("document".into(), JsValue::Undefined),
///     ("query".into(), JsValue::String("q".into())),
/// ].into());
/// assert_eq!(selector.canonical(Locale::EnUs).as_deref(),
///     Some(r#"{"botId":"b","document":undefined,"query":"q"}"#));
/// assert_eq!(json_stringify(&selector).as_deref(), Some(r#"{"botId":"b","query":"q"}"#));
/// ```
#[derive(Deserialize)]
#[serde(untagged)]
pub enum JsValue {
    #[serde(skip)]
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Self>),
    Object(IndexMap<String, Self>),
}

impl JsValue {
    /// store.ts returns JS undefined at the root, not the string "undefined".
    pub fn canonical(&self, locale: Locale) -> Option<String> {
        self.encode(Format::Canonical(locale))
    }

    fn encode(&self, format: Format) -> Option<String> {
        if matches!(self, Self::Undefined) {
            return None;
        }
        let mut out = String::new();
        Node::Js(self).write(&mut out, format);
        Some(out)
    }
}

/// JSON.stringify without a replacer or indentation. Takes ordered input
/// deliberately: the original insertion order cannot be recovered from jsonb.
/// Root undefined returns None, undefined members are omitted and undefined
/// array elements become null.
pub fn json_stringify(value: &JsValue) -> Option<String> {
    value.encode(Format::Compact)
}

/// Compact JSON.stringify for an already decoded JSON tree. Reuse its
/// fields and strings without allocating a second JsValue tree.
pub fn json_stringify_value(value: &Value) -> String {
    let mut out = String::new();
    Node::Json(value).write(&mut out, Format::Compact);
    out
}

/// JSON.stringify(value, null, 2), as used for the optional formatted text
/// in file-preview.ts. No trailing newline. Apply the preview's eligibility
/// checks separately, then hash the compact revision tuple.
pub fn json_stringify_pretty(value: &JsValue) -> Option<String> {
    value.encode(Format::Pretty(0))
}

#[derive(Clone, Copy)]
enum Format {
    Canonical(Locale),
    Compact,
    Pretty(usize),
}

impl Format {
    fn nested(self) -> Self {
        match self {
            Self::Pretty(depth) => Self::Pretty(depth + 1),
            other => other,
        }
    }

    fn indent(self, out: &mut String) {
        if let Self::Pretty(depth) = self {
            out.push('\n');
            for _ in 0..depth {
                out.push_str("  ");
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Node<'a> {
    Json(&'a Value),
    Js(&'a JsValue),
}

impl<'a> Node<'a> {
    fn write(self, out: &mut String, format: Format) {
        use Node::{Js, Json};
        match self {
            Js(JsValue::Undefined) => out.push_str("undefined"),
            Json(Value::Null) | Js(JsValue::Null) => out.push_str("null"),
            Json(Value::Bool(b)) | Js(JsValue::Bool(b)) => {
                out.push_str(if *b { "true" } else { "false" })
            }
            // This cast also rounds unsafe integers the way JSON.parse does.
            // An arbitrary-precision number outside f64 would become nonfinite.
            Json(Value::Number(n)) => number(out, n.as_f64().unwrap_or(f64::INFINITY)),
            Js(JsValue::Number(n)) => number(out, *n),
            Json(Value::String(s)) | Js(JsValue::String(s)) => quote(out, s),
            Json(Value::Array(a)) => Self::array(out, format, a.iter().map(Json)),
            Js(JsValue::Array(a)) => Self::array(out, format, a.iter().map(Js)),
            Json(Value::Object(m)) => {
                Self::object(out, format, m.iter().map(|(k, v)| (k, Json(v))))
            }
            Js(JsValue::Object(m)) => Self::object(out, format, m.iter().map(|(k, v)| (k, Js(v)))),
        }
    }

    fn array(out: &mut String, format: Format, items: impl ExactSizeIterator<Item = Self>) {
        out.push('[');
        let nested = format.nested();
        let populated = items.len() != 0;
        for (i, item) in items.enumerate() {
            if i != 0 {
                out.push(',');
            }
            nested.indent(out);
            // Array.map(canonical).join(",") leaves an empty slot.
            if matches!(item, Self::Js(JsValue::Undefined)) {
                if !matches!(format, Format::Canonical(_)) {
                    out.push_str("null");
                }
            } else {
                item.write(out, nested);
            }
        }
        if populated {
            format.indent(out);
        }
        out.push(']');
    }

    fn object(out: &mut String, format: Format, entries: impl Iterator<Item = (&'a String, Self)>) {
        let mut fields: Vec<_> = entries
            .filter(|(_, v)| {
                matches!(format, Format::Canonical(_)) || !matches!(v, Self::Js(JsValue::Undefined))
            })
            .collect();
        // Object.entries puts canonical uint32 indices (except 2^32-1)
        // first. Both sorts must be stable, including collation ties.
        fields.sort_by_key(|(key, _)| index(key));
        if let Format::Canonical(locale) = format {
            let collator = locale.collator();
            fields.sort_by(|a, b| collator.compare(a.0, b.0));
        }
        out.push('{');
        let nested = format.nested();
        let populated = !fields.is_empty();
        for (i, (key, value)) in fields.into_iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            nested.indent(out);
            quote(out, key);
            out.push(':');
            if matches!(format, Format::Pretty(_)) {
                out.push(' ');
            }
            value.write(out, nested);
        }
        if populated {
            format.indent(out);
        }
        out.push('}');
    }
}

fn index(name: &str) -> u32 {
    if name.starts_with('+') || (name.len() > 1 && name.starts_with('0')) {
        return u32::MAX;
    }
    name.parse().unwrap_or(u32::MAX)
}

fn number(out: &mut String, n: f64) {
    if n.is_finite() {
        out.push_str(ryu_js::Buffer::new().format_finite(n));
    } else {
        out.push_str("null");
    }
}

fn quote(out: &mut String, s: &str) {
    // JSON serialization of a Rust str has no invalid scalar or map key.
    out.push_str(&serde_json::to_string(s).expect("Rust strings are JSON strings"));
}
