use super::*;
use std::sync::LazyLock;

pub(super) static CATALOG: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(env!("CARGO_MANIFEST_DIR"),"/../../../../apps/apple/Packages/NexClientKit/Sources/NexClientKit/Resources/file-formats.json"))).expect("file format catalog")
});

fn format(name: &str) -> Option<&'static Value> {
    let name = name.to_lowercase();
    let formats = CATALOG["formats"].as_array()?;
    for key in ["names", "prefixes", "extensions"] {
        for format in formats {
            if format[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|v| match key {
                    "names" => name == v,
                    "prefixes" => name.starts_with(v),
                    _ => name.rsplit_once('.').is_some_and(|(_, ext)| ext == v),
                })
            {
                return Some(format);
            }
        }
    }
    None
}

// TextDecoder streams only a partial read. Preserve the UTF-8 BOM, but
// consume the UTF-16 byte order mark before checking for embedded NULs.
fn text(b: &[u8], partial: bool) -> String {
    let little = b.starts_with(&[255, 254]);
    if little || b.starts_with(&[254, 255]) {
        let (pairs, tail) = b[2..].as_chunks::<2>();
        let mut units = pairs
            .iter()
            .map(|pair| {
                if little {
                    u16::from_le_bytes(*pair)
                } else {
                    u16::from_be_bytes(*pair)
                }
            })
            .collect::<Vec<_>>();
        if units.last().is_some_and(|c| (0xd800..=0xdbff).contains(c)) {
            if partial {
                units.pop();
            }
        } else if !partial && !tail.is_empty() {
            units.push(0xfffd);
        }
        return String::from_utf16_lossy(&units);
    }
    let mut end = b.len();
    if partial {
        for i in b.len().saturating_sub(3)..b.len() {
            if let Err(e) = std::str::from_utf8(&b[i..])
                && e.error_len().is_none()
            {
                end = i + e.valid_up_to();
                break;
            }
        }
    }
    String::from_utf8_lossy(&b[..end]).into_owned()
}

pub(super) fn source(mut view: Value, bytes: Vec<u8>) -> Value {
    let content = text(&bytes, view["truncated"] == true);
    if content.contains('\0') {
        view["kind"] = json!("binary");
        view["truncated"] = json!(false);
        return view;
    }
    if let Some(entry) = view["name"].as_str().and_then(format) {
        view["format"] = entry["label"].clone();
        if content.encode_utf16().take(200_001).count() <= 200_000
            && let Some(lang) = entry["syntax"].as_str()
        {
            view["highlights"] = syntax::highlights(lang, &content);
        }
    }
    view["content"] = Value::String(content);
    view
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn node_inputs() {
        let cases: Value = serde_json::from_str(include_str!(
            "../../../../../../fixtures/D25/cli-files.json"
        ))
        .unwrap();
        for case in cases.as_array().unwrap() {
            let path = case["path"].as_str().unwrap();
            let (kind, mime) = classify(path);
            assert_eq!(kind, case["kind"], "{path}");
            assert_eq!(mime, case["mime"], "{path}");
            assert_eq!(
                text(
                    &STANDARD.decode(case["data"].as_str().unwrap()).unwrap(),
                    case["partial"] == true
                ),
                case["content"]
            );
        }
    }
    #[test]
    fn highlights_count_utf16_units_and_skip_binary() {
        let v = json!({"kind":"text","name":"main.rs","truncated":true});
        let rs = source(v.clone(), b"let x = 1;".to_vec());
        assert_eq!(rs["format"], "Rust");
        assert_eq!(rs["highlights"][0]["kind"], "keyword");
        assert!(
            source(v.clone(), "😀".repeat(100001).into_bytes())
                .get("highlights")
                .is_none()
        );
        let b = source(v, vec![0x41, 0]);
        assert_eq!(b["kind"], "binary");
        assert_eq!(b["truncated"], false);
        assert!(b.get("content").is_none());
    }
}
