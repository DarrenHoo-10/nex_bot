use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::{CoreError, legacy_crypto::WorkspaceCipher};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::process::{Command, Stdio};

// Synthetic inputs shared with scripts/legacy-crypto.mjs.
const ROOT: [u8; 32] = [0x5a; 32];
const DIRECTORY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Samples {
    directory: Option<String>,
    messages: Vec<Message>,
    invalid_utf8: String,
}

#[derive(Deserialize)]
struct Message {
    text: String,
    encrypted: String,
}

fn samples() -> Vec<Samples> {
    serde_json::from_str(include_str!("fixtures/legacy-crypto.json")).unwrap()
}

fn reject(cipher: &WorkspaceCipher, encoded: &str) {
    assert!(!cipher.verify(encoded));
    assert!(matches!(cipher.decrypt(encoded), Err(CoreError::Internal)));
    assert!(matches!(
        cipher.decrypt_json::<Value>(encoded),
        Err(CoreError::Internal)
    ));
}

#[test]
fn decrypts_original_typescript_frames_in_the_right_workspace_only() {
    let fixtures = samples();
    assert_eq!(fixtures.len(), 2);
    assert!(fixtures[0].directory.is_none());
    assert_eq!(fixtures[1].directory.as_deref(), Some(DIRECTORY));
    let primary = WorkspaceCipher::from_workspace_key(&ROOT).unwrap();
    let secondary = WorkspaceCipher::from_root(&ROOT, Some(DIRECTORY)).unwrap();
    let neighbor = WorkspaceCipher::from_root(&ROOT, Some(&"a".repeat(64))).unwrap();
    for sample in fixtures {
        let directory = sample.directory.as_deref();
        let cipher = WorkspaceCipher::from_root(&ROOT, directory).unwrap();
        let wrong_root = WorkspaceCipher::from_root(&[0x5b; 32], directory).unwrap();
        reject(&cipher, &sample.invalid_utf8);
        assert_eq!(sample.messages.len(), 5);
        for message in sample.messages {
            let encoded = &message.encrypted;
            assert!(cipher.verify(encoded));
            assert!(cipher.decrypt(encoded).unwrap().as_str() == message.text);
            assert_eq!(primary.verify(encoded), directory.is_none());
            assert_eq!(secondary.verify(encoded), directory.is_some());
            reject(&wrong_root, encoded);
            reject(&neighbor, encoded);
        }
    }
}

#[test]
fn rejects_invalid_key_material_and_directory_names() {
    for len in [0, 16, 31, 33, 64] {
        let root = vec![1; len];
        for directory in [None, Some(DIRECTORY)] {
            assert!(matches!(
                WorkspaceCipher::from_root(&root, directory),
                Err(CoreError::Invalid)
            ));
        }
        assert!(WorkspaceCipher::from_workspace_key(&root).is_err());
    }
    for dir in [
        "",
        "primary",
        &"a".repeat(63),
        &"a".repeat(65),
        &"A".repeat(64),
        &"g".repeat(64),
        &"/".repeat(64),
        &"é".repeat(32),
    ] {
        assert!(matches!(
            WorkspaceCipher::from_root(&ROOT, Some(dir)),
            Err(CoreError::Invalid)
        ));
    }
}

#[test]
fn rejects_damaged_truncated_and_noncanonical_frames() {
    let cipher = WorkspaceCipher::from_root(&ROOT, None).unwrap();
    let original = cipher.encrypt("a test 🗝").unwrap();
    let frame = STANDARD.decode(&original).unwrap();
    assert_eq!(frame.len(), 12 + "a test 🗝".len() + 16);
    for i in 0..frame.len() {
        let mut broken = frame.clone();
        broken[i] ^= 1;
        reject(&cipher, &STANDARD.encode(broken));
        reject(&cipher, &STANDARD.encode(&frame[..i]));
    }
    for bad in [
        "invalid!",
        &format!("{original}\n"),
        &format!("{original}="),
    ] {
        reject(&cipher, bad);
    }
    let empty = cipher.encrypt("").unwrap();
    assert_eq!(STANDARD.decode(&empty).unwrap().len(), 28);
    assert!(cipher.decrypt(&empty).unwrap().is_empty());
    reject(&cipher, empty.trim_end_matches('='));
}

#[test]
fn fresh_ivs_and_typed_json_use_the_same_text_format() {
    let long = "a\0长🦀".repeat(131_072);
    for directory in [None, Some(DIRECTORY)] {
        let cipher = WorkspaceCipher::from_root(&ROOT, directory).unwrap();
        let first = cipher.encrypt(&long).unwrap();
        let second = cipher.encrypt(&long).unwrap();
        assert!(first[..16] != second[..16]);
        assert!(cipher.verify(&first));
        assert!(cipher.decrypt(&first).unwrap().as_str() == long);
        assert!(cipher.decrypt_json::<Value>(&first).is_err());
        let text = r#"{"v":1,"item":"test","values":{"x":"值"}}"#;
        let envelope: Value = serde_json::from_str(text).unwrap();
        let sealed = cipher.encrypt_json(&envelope).unwrap();
        assert!(cipher.decrypt(&sealed).unwrap().as_str() == text);
        assert!(
            cipher
                .decrypt_json::<Value>(&cipher.encrypt(text).unwrap())
                .unwrap()
                == envelope
        );
    }
}

#[derive(Serialize)]
struct RoundTrip {
    directory: Option<String>,
    text: String,
    encrypted: String,
}

// Keep the default Rust suite usable after retirement of personal-os.
// Run with cargo test -p core-domain --test legacy_crypto -- --include-ignored.
#[test]
#[ignore = "live bidirectional comparison requires Node 24+ and the legacy TypeScript checkout"]
fn old_node_decrypts_fresh_rust_frames_and_encrypts_them_back() {
    let mut cases = Vec::new();
    for sample in samples() {
        let cipher = WorkspaceCipher::from_root(&ROOT, sample.directory.as_deref()).unwrap();
        let texts = sample
            .messages
            .into_iter()
            .map(|m| m.text)
            .chain(["a\0长🦀".repeat(131_072)]);
        for text in texts {
            let encrypted = cipher.encrypt(&text).unwrap();
            cases.push(RoundTrip {
                directory: sample.directory.clone(),
                text,
                encrypted,
            });
        }
    }
    assert_eq!(cases.len(), 12);
    let mut node = Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../scripts/legacy-crypto.mjs"
        ))
        .arg("--roundtrip")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("Node 24+");
    serde_json::to_writer(node.stdin.take().unwrap(), &cases).unwrap();
    let response = node.wait_with_output().unwrap();
    assert!(response.status.success());
    let replies: Vec<String> = serde_json::from_slice(&response.stdout).unwrap();
    assert_eq!(replies.len(), cases.len());
    for (case, reply) in cases.iter().zip(replies) {
        let cipher = WorkspaceCipher::from_root(&ROOT, case.directory.as_deref()).unwrap();
        assert!(cipher.verify(&reply));
        assert!(cipher.decrypt(&reply).unwrap().as_str() == case.text);
    }
}

#[test]
fn json_frame_fits_escaped_utf8_and_rejects_length_changes() {
    use std::cell::Cell;

    let cipher = WorkspaceCipher::from_root(&ROOT, Some(DIRECTORY)).unwrap();
    let value = serde_json::json!({"text": "中文\n\u{0}\"🗝".repeat(8192), "empty": []});
    let frame = cipher.encrypt_json(&value).unwrap();
    let expected = serde_json::to_vec(&value).unwrap();
    assert_eq!(
        STANDARD.decode(&frame).unwrap().len(),
        12 + expected.len() + 16
    );
    assert!(cipher.decrypt(&frame).unwrap().as_bytes() == expected);
    assert!(cipher.decrypt_json::<Value>(&frame).unwrap() == value);

    // A stateful serializer must not grow the buffer or leave padding.
    struct Changing(Cell<bool>);
    impl Serialize for Changing {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let long = self.0.get();
            self.0.set(!long);
            serializer.serialize_str(if long { "longer" } else { "x" })
        }
    }
    for long_first in [true, false] {
        assert!(matches!(
            cipher.encrypt_json(&Changing(Cell::new(long_first))),
            Err(CoreError::Internal)
        ));
    }
}
