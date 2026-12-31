use super::{Values, error};
use crate::{Result, legacy_crypto::WorkspaceCipher};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use zeroize::Zeroizing;

pub struct VaultKey(WorkspaceCipher);

#[derive(Serialize, Deserialize)]
struct Envelope<T> {
    v: u8,
    item: String,
    values: T,
}

impl VaultKey {
    /// For the original workspace omit the directory key. Never substitute a generated root.
    pub fn from_root(root: &[u8], directory: Option<&str>) -> Result<Self> {
        WorkspaceCipher::from_root(root, directory).map(Self)
    }
    pub fn encrypt(&self, text: &str) -> Result<String> {
        self.0.encrypt(text)
    }
    pub fn encrypt_json<T: Serialize + ?Sized>(&self, value: &T) -> Result<String> {
        self.0.encrypt_json(value)
    }
    pub fn decrypt(&self, ciphertext: &str) -> Result<Zeroizing<String>> {
        self.0.decrypt(ciphertext)
    }
    pub fn seal(&self, id: &str, values: &Values) -> Result<String> {
        self.encrypt_json(&Envelope {
            v: 1,
            item: id.to_owned(),
            values: &values.0,
        })
    }
    pub fn open(&self, id: &str, ciphertext: &str) -> Result<Values> {
        Self::open_with_cipher(&self.0, id, ciphertext)
    }
    /// Use the same envelope validation for callers already holding the
    /// workspace cipher. No key material is exported or rederived.
    pub fn open_with_cipher(
        cipher: &WorkspaceCipher,
        id: &str,
        ciphertext: &str,
    ) -> Result<Values> {
        let clear = cipher
            .decrypt(ciphertext)
            .map_err(|_| error(500, "密钥密文解密失败"))?;
        let envelope: Envelope<BTreeMap<String, String>> =
            serde_json::from_str(&clear).map_err(|_| error(500, "密钥密文校验失败"))?;
        let values = Values(envelope.values);
        if envelope.v != 1 || envelope.item != id {
            return Err(error(500, "密钥密文校验失败"));
        }
        Ok(values)
    }
}
#[test]
fn envelope_is_item_bound_and_output_redacts_longest_first() {
    let key = VaultKey::from_root(&[42; 32], None).expect("fixture");
    let v = Values(BTreeMap::from([
        ("a".into(), "short".into()),
        ("b".into(), "shorter".into()),
    ]));
    assert!(matches!(
        key.decrypt("bad"),
        Err(crate::CoreError::Internal)
    ));
    let encrypted = key.seal("a", &v).expect("seal");
    assert!(key.open("b", &encrypted).is_err());
    assert_eq!(
        key.open("a", &encrypted)
            .expect("open")
            .redact("shorter short"),
        "[已隐藏] [已隐藏]"
    );
    assert_ne!(key.seal("a", &v).expect("fresh nonce"), encrypted);
}
#[test]
fn encoded_variants_are_removed_even_in_json() {
    use base64::{
        Engine,
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    };
    let sample = "a\n\"! /我";
    let v = Values(BTreeMap::from([("p".into(), sample.into())]));
    let escaped = serde_json::to_string(sample).expect("encoded");
    for s in [
        sample,
        &STANDARD.encode(sample),
        &URL_SAFE_NO_PAD.encode(sample),
        "a%0A%22!%20%2F%E6%88%91",
        &escaped[1..escaped.len() - 1],
    ] {
        assert!(v.redact(s) == "[已隐藏]");
    }
}

#[test]
fn shared_frames_preserve_envelope_validation_and_workspace_scope() {
    let root = [7; 32];
    let name = "b".repeat(64);
    let item = "sec_aaaaaaaaaaaa";
    for directory in [None, Some(name.as_str())] {
        let key = VaultKey::from_root(&root, directory).expect("vault");
        let shared = WorkspaceCipher::from_root(&root, directory).expect("cipher");
        let body = serde_json::json!({"v":1,"item":item,"values":{"pwd":"test"}});
        let frame = shared.encrypt_json(&body).expect("frame");
        let value = key.open(item, &frame).expect("bound");
        let sealed = key.seal(item, &value).expect("seal");
        assert_eq!(
            shared
                .decrypt_json::<serde_json::Value>(&sealed)
                .expect("envelope"),
            body
        );
        let other = VaultKey::from_root(&root, Some(&"c".repeat(64))).expect("other");
        assert!(other.open(item, &frame).is_err());
        let mut invalid = body;
        invalid["v"] = serde_json::json!(2);
        assert!(
            key.open(item, &shared.encrypt_json(&invalid).expect("version"))
                .is_err()
        );
    }
}
