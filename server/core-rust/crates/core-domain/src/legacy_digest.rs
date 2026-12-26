//! Compatibility with personal-os/store.ts. The caller selects the preimage:
//! raw text, canonical(value), or JSON.stringify(value). Never canonicalize
//! a signature or replace a domain's existing pre-processing with this module.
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

/// Match the original Node process's Intl.Collator, never the Rust host.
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
    Node::Json(value).write(&mut out, Some(locale));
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
        self.encode(Some(locale))
    }

    fn encode(&self, sort: Option<Locale>) -> Option<String> {
        if matches!(self, Self::Undefined) {
            return None;
        }
        let mut out = String::new();
        Node::Js(self).write(&mut out, sort);
        Some(out)
    }
}

/// JSON.stringify without a replacer or indentation. Takes ordered input
/// deliberately: the original insertion order cannot be recovered from jsonb.
/// Root undefined returns None, undefined members are omitted and undefined
/// array elements become null.
pub fn json_stringify(value: &JsValue) -> Option<String> {
    value.encode(None)
}

#[derive(Clone, Copy)]
enum Node<'a> {
    Json(&'a Value),
    Js(&'a JsValue),
}

impl<'a> Node<'a> {
    fn write(self, out: &mut String, sort: Option<Locale>) {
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
            Json(Value::Array(a)) => Self::array(out, sort, a.iter().map(Json)),
            Js(JsValue::Array(a)) => Self::array(out, sort, a.iter().map(Js)),
            Json(Value::Object(m)) => Self::object(out, sort, m.iter().map(|(k, v)| (k, Json(v)))),
            Js(JsValue::Object(m)) => Self::object(out, sort, m.iter().map(|(k, v)| (k, Js(v)))),
        }
    }

    fn array(out: &mut String, sort: Option<Locale>, items: impl Iterator<Item = Self>) {
        out.push('[');
        for (i, item) in items.enumerate() {
            if i != 0 {
                out.push(',');
            }
            // Array.map(canonical).join(",") leaves an empty slot.
            if matches!(item, Self::Js(JsValue::Undefined)) {
                if sort.is_none() {
                    out.push_str("null");
                }
            } else {
                item.write(out, sort);
            }
        }
        out.push(']');
    }

    fn object(
        out: &mut String,
        sort: Option<Locale>,
        entries: impl Iterator<Item = (&'a String, Self)>,
    ) {
        let mut fields: Vec<_> = entries
            .filter(|(_, v)| sort.is_some() || !matches!(v, Self::Js(JsValue::Undefined)))
            .collect();
        // Object.entries puts canonical uint32 indices (except 2^32-1)
        // first. Both sorts must be stable, including collation ties.
        fields.sort_by_key(|(key, _)| index(key));
        if let Some(locale) = sort {
            let collator = locale.collator();
            fields.sort_by(|a, b| collator.compare(a.0, b.0));
        }
        out.push('{');
        for (i, (key, value)) in fields.into_iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            quote(out, key);
            out.push(':');
            value.write(out, sort);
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
