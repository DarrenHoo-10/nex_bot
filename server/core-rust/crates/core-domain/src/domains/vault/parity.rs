//! Synthetic legacy vectors captured with Node 24 from the revision in the fixture.
//! Sources: shared/{secrets,redact}.ts, server/redact.ts and
//! server/personal-os/{auto-approval,channel-tasks}.ts.
use super::*;
use crate::domains::approvals::{app_only, excerpt, sensitive};

fn fixture() -> (Value, Masks) {
    let cases: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/D09/legacy-review.json"
    ))
    .expect("legacy vectors");
    let values = Values(
        cases["secretValues"]
            .as_array()
            .expect("synthetic case")
            .iter()
            .enumerate()
            .map(|(i, x)| {
                (
                    i.to_string(),
                    x.as_str().expect("synthetic case").to_owned(),
                )
            })
            .collect(),
    );
    let mut masks = Masks::default();
    masks.include(&values);
    (cases, masks)
}

#[test]
fn legacy_approval_gates_both_directions() {
    let (cases, masks) = fixture();
    for row in cases["sensitive"].as_array().expect("synthetic case") {
        let s = row["text"].as_str().expect("synthetic case");
        assert_eq!(
            sensitive(s) || masks.contains(s),
            row["sensitive"],
            "input {s}"
        );
        assert_eq!(excerpt(s, 8, &masks), row["excerpt"], "excerpt {s}");
    }
    for row in cases["only"].as_array().expect("synthetic case") {
        let s = row["text"].as_str().expect("synthetic case");
        assert_eq!(
            app_only("device.exec", s, false),
            row["appOnly"],
            "app only {s}"
        );
    }
    assert!(app_only("device.exec", "{}", true));
    assert!(app_only("secret.read", "{}", false));
}
#[test]
fn legacy_mask_variants_at_every_character_boundary() {
    let (cases, masks) = fixture();
    for row in cases["masks"].as_array().expect("synthetic case") {
        let input = row["input"].as_str().expect("synthetic case");
        assert_eq!(masks.redact(input), row["text"]);
        for (i, _) in input.char_indices() {
            let mut stream = masks.stream();
            let out = stream.push(&input[..i]) + &stream.push(&input[i..]) + &stream.flush();
            assert_eq!(out, row["text"], "split {i}");
            assert_eq!(stream.count, row["count"]);
        }
    }
    let stream_case = &cases["stream"];
    let mut stream = masks.stream();
    for (i, s) in stream_case["chunks"]
        .as_array()
        .expect("synthetic case")
        .iter()
        .enumerate()
    {
        assert_eq!(
            stream.push(s.as_str().expect("synthetic case")),
            stream_case["output"][i]
        );
    }
    assert_eq!(stream.flush(), stream_case["flush"]);
    assert_eq!(stream.count, stream_case["count"]);
    assert_eq!(stream.push("safe fixt"), "safe ");
    stream.discard();
    assert_eq!(stream.flush(), "");
    assert_eq!(stream.push("fixture"), "");
    let mut rotated = masks.stream();
    assert_eq!(rotated.push(&stream.take_buffer()), "");
    assert_eq!(rotated.push("-value"), "[已隐藏]");
    assert_eq!(rotated.flush(), "");
}

#[test]
fn legacy_deep_mask_handles_keys_depth_and_trusted_tokens() {
    let (cases, masks) = fixture();
    let example = &cases["deep"];
    let (masked, n) = masks.mask_deep(&example["input"]);
    assert_eq!(masked, example["value"]);
    assert_eq!(n, example["count"]);
    let mut keep = MaskKeep::default();
    keep.keys.insert("fixture");
    keep.values.entry("type").or_default().insert("fixture");
    assert_eq!(
        masks.mask_deep_with(&json!({"type":"fixture","fixture":"fixture"}), &keep),
        (json!({"type":"fixture","fixture":"[已隐藏]"}), 1)
    );
    let mut deep = json!({"inner":"fixture"});
    for _ in 0..49 {
        deep = json!([deep])
    }
    let (value, n) = masks.mask_deep(&deep);
    assert_eq!(n, 1);
    assert_eq!(
        value.pointer(&"/0".repeat(49)).expect("synthetic case"),
        "[已隐藏：层级过深]"
    );
}

#[test]
fn bot_history_is_checked_before_clipping_but_the_current_action_is_never_omitted() {
    use crate::domains::approvals::{Model, Origin, Review};
    let (_, masks) = fixture();
    let model = Model {
        connection_id: "c".into(),
        model: "m".into(),
        version: 1,
        context_window: 16384,
        max_output: 256,
    };
    let mut review = Review {
        id: "r".into(),
        source: "NexBot".into(),
        tool: "device.exec".into(),
        summary: json!({"command":"cat sec_fetch_site.ts","max_tokens":256,"secrets":[]})
            .to_string(),
        detail: None,
        expires: 9007199254740991,
        origin: Origin::Bot {
            hash: "a".repeat(64),
            last_input: Some(1),
            app_only: false,
            authorization: crate::domains::models::ImageAuth::Channel,
        },
        context: json!({"objective":"check fixture-value","inputs":["read this",format!("{}fixture-value","a".repeat(1199))]}),
    };
    let prompt = review.prompt("", &model, &masks).expect("safe action");
    let material: Value = serde_json::from_str(&prompt.content).expect("content");
    assert_eq!(material["context"]["objective"], "[敏感内容已省略]");
    assert_eq!(
        material["context"]["inputs"],
        json!(["read this", "[敏感内容已省略]"])
    );
    assert_eq!(
        review.prompt("fixture-value", &model, &masks).err(),
        Some("包含敏感信息")
    );
    review.detail = Some("fixture-value".into());
    assert_eq!(
        review.prompt("", &model, &masks).err(),
        Some("包含敏感信息")
    );
    review.detail = None;
    review.summary = json!({"command":"fixture-value"}).to_string();
    assert_eq!(
        review.prompt("", &model, &masks).err(),
        Some("包含敏感信息")
    );
}

#[test]
fn long_repeated_fields_hide_full_matches_and_keep_unrelated_receipts() {
    let mut masks = Masks::default();
    let repeated = "a".repeat(8192);
    masks.include_injected(&repeated);
    let receipt = json!({"error":"invalid request","value":repeated});
    let (masked, count) = masks.mask_deep(&receipt);
    assert_eq!(count, 1);
    assert_eq!(
        masked,
        json!({"error":"invalid request","value":"[已隐藏]"})
    );
}

#[test]
fn overlapping_prefixes_and_rotated_masks_keep_the_longest_match() {
    let mut masks = Masks::default();
    let add = |m: &mut Masks, text: &str| {
        m.include(&Values([("field".into(), text.into())].into()));
    };
    add(&mut masks, "abcd");
    assert_eq!(masks.redact("abcd"), "[已隐藏]");
    add(&mut masks, "abcdefgh");
    add(&mut masks, "cdefghi");
    add(&mut masks, "ghijkl");
    let mut stream = masks.stream();
    assert_eq!(stream.push("okabcd"), "ok");
    assert_eq!(stream.push("efgh"), "[已隐藏]");
    assert_eq!(stream.push("ijklabc"), "ijkl");
    assert_eq!(stream.flush(), "abc");
    assert_eq!(stream.count, 1);
    let long = "A".repeat(1023) + "B";
    add(&mut masks, &long);
    let text = "A".repeat(1024 * 1024);
    assert!(!masks.contains(&text));
    let mut stream = masks.stream();
    assert_eq!(stream.push(&text), text[..text.len() - 1023]);
    assert_eq!(stream.push("B"), "[已隐藏]");
    assert_eq!(stream.flush(), "");
}

/// Protocol values may be a single character. They keep the label of their
/// caller, take the longest match and survive a cut at every position.
#[test]
fn literals_hide_short_and_overlapping_values_across_chunks() {
    let masks = Masks::literals(["a", "ab", "中", "", "token-1", "token-12"], "[x]");
    let input = "cab 中文 token-12 token-1 ba";
    let hidden = "c[x] [x]文 [x] [x] b[x]";
    let mut count = 0;
    assert_eq!(masks.redact_counted(input, &mut count), hidden);
    assert_eq!(count, 5);
    for (i, _) in input.char_indices() {
        let mut stream = masks.stream();
        let mut out = stream.push(&input[..i]);
        out += &stream.push(&input[i..]);
        out += &stream.flush();
        assert_eq!((out.as_str(), stream.count), (hidden, 5), "cut at {i}");
    }
    assert!(masks.contains("xax") && !masks.contains("文b"));
}

#[test]
fn masks_merge_is_monotonic_and_owned_stream_masker_handles_utf8_and_rotation() {
    use std::sync::Arc;

    let mut initial = Masks::default();
    assert!(initial.is_empty());
    initial.include(&Values(
        [
            ("k1".into(), "sk-old-secret-1234".into()),
            ("zh".into(), "秘密口令甲乙".into()),
        ]
        .into(),
    ));
    assert!(!initial.is_empty());
    // Merging an identical set is a no-op and keeps cached automatons.
    let same = initial.clone();
    assert!(!initial.merge(&same));

    // Split ASCII & Chinese secrets across chunk boundaries, plus normal trailing text
    // whose suffix matches a secret prefix.
    let mut stream = Arc::new(initial.clone()).into_stream();
    assert_eq!(stream.push("前缀 sk-old-"), "前缀 ");
    assert!(stream.has_pending());
    assert_eq!(stream.push("secret-1234 与 秘密"), "[已隐藏] 与 ");
    assert_eq!(stream.push("口令甲乙，结尾是秘密"), "[已隐藏]，结尾是");
    // Normal Chinese suffix matching prefix of "秘密口令甲乙" must be preserved on flush.
    assert_eq!(stream.flush(), "秘密");
    assert!(!stream.has_pending());

    // Mid-stream rotation: old secret removed from fresh vault, new secret added.
    // Monotonic merge keeps both old and new secrets protected and re-checks the held tail.
    let mut stream = Arc::new(initial.clone()).into_stream();
    assert_eq!(stream.push("hello sk-"), "hello ");
    let mut rotated_fresh = Masks::default();
    rotated_fresh.include(&Values([("k2".into(), "sk-new-secret-5678".into())].into()));
    let mut union = initial.clone();
    assert!(union.merge(&rotated_fresh));
    let union = Arc::new(union);
    assert_eq!(stream.update_masks(union.clone()), "");
    assert_eq!(stream.push("new-secret-5678 and sk-old-"), "[已隐藏] and ");
    assert_eq!(stream.push("secret-1234"), "[已隐藏]");
    assert_eq!(stream.flush_with(union), "");

    // Fail-closed discard clears buffered tail without emitting plaintext.
    let mut stream = Arc::new(initial).into_stream();
    assert_eq!(stream.push("leak sk-old"), "leak ");
    assert!(stream.has_pending());
    stream.discard();
    assert!(!stream.has_pending());
    assert_eq!(stream.flush(), "");
}
