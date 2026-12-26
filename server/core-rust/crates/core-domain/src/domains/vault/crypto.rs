use super::{Values, error};
use crate::{CoreError, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use zeroize::Zeroizing;

pub struct VaultKey(Zeroizing<[u8; 32]>);

#[derive(Serialize, Deserialize)]
struct Envelope<T> {
    v: u8,
    item: String,
    values: T,
}

impl VaultKey {
    /// For the original workspace omit the directory key. Never substitute a generated root.
    pub fn from_root(root: &[u8], directory: Option<&str>) -> Result<Self> {
        let mut key = Zeroizing::new([0; 32]);
        if root.len() != 32 {
            return Err(CoreError::Invalid);
        }
        if let Some(name) = directory {
            if name.len() != 64
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            {
                return Err(CoreError::Invalid);
            }
            let derived = hmac::sign(
                &hmac::Key::new(hmac::HMAC_SHA256, root),
                format!("nexbot-workspace-v1:{name}").as_bytes(),
            );
            key.copy_from_slice(derived.as_ref())
        } else {
            key.copy_from_slice(root)
        }
        Ok(Self(key))
    }
    fn cipher(&self) -> Result<LessSafeKey> {
        UnboundKey::new(&AES_256_GCM, self.0.as_slice())
            .map(LessSafeKey::new)
            .map_err(|_| CoreError::Internal)
    }
    pub fn encrypt(&self, bytes: &[u8]) -> Result<String> {
        let mut iv = [0; 12];
        SystemRandom::new()
            .fill(&mut iv)
            .map_err(|_| CoreError::Internal)?;
        let mut message = Zeroizing::new(bytes.to_vec());
        let tag = self
            .cipher()?
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(iv),
                Aad::empty(),
                message.as_mut_slice(),
            )
            .map_err(|_| CoreError::Internal)?;
        Ok(STANDARD.encode([iv.as_slice(), &message, tag.as_ref()].concat()))
    }
    pub fn decrypt(&self, ciphertext: &str) -> Result<Zeroizing<Vec<u8>>> {
        let denied = || error(500, "密钥密文解密失败");
        let mut bytes = Zeroizing::new(STANDARD.decode(ciphertext).map_err(|_| denied())?);
        if bytes.len() < 28 {
            return Err(denied());
        }
        let (iv, data) = bytes.split_at_mut(12);
        let nonce = Nonce::try_assume_unique_for_key(iv).map_err(|_| denied())?;
        let clear = self
            .cipher()?
            .open_in_place(nonce, Aad::empty(), data)
            .map_err(|_| denied())?;
        Ok(Zeroizing::new(clear.to_vec()))
    }
    pub fn seal(&self, id: &str, values: &Values) -> Result<String> {
        let clear = Zeroizing::new(
            serde_json::to_vec(&Envelope {
                v: 1,
                item: id.to_string(),
                values: &values.0,
            })
            .map_err(|_| CoreError::Internal)?,
        );
        self.encrypt(&clear)
    }
    pub fn open(&self, id: &str, ciphertext: &str) -> Result<Values> {
        let clear = self.decrypt(ciphertext)?;
        let envelope: Envelope<BTreeMap<String, String>> =
            serde_json::from_slice(&clear).map_err(|_| error(500, "密钥密文校验失败"))?;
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
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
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
fn legacy_iv_body_tag_and_directory_derivation() {
    let root = [7; 32];
    let name = "b".repeat(64);
    for directory in [None, Some(name.as_str())] {
        let key = VaultKey::from_root(&root, directory).expect("fixture");
        let mut raw = root;
        if let Some(d) = directory {
            let tag = hmac::sign(
                &hmac::Key::new(hmac::HMAC_SHA256, &root),
                format!("nexbot-workspace-v1:{d}").as_bytes(),
            );
            raw.copy_from_slice(tag.as_ref());
        }
        let legacy = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &raw).expect("key"));
        let iv = [8; 12];
        let mut clear = br#"{"v":1,"item":"sec_aaaaaaaaaaaa","values":{"pwd":"test"}}"#.to_vec();
        legacy
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut clear)
            .expect("legacy");
        let item = "sec_aaaaaaaaaaaa";
        let value = key
            .open(item, &STANDARD.encode([iv.as_slice(), &clear].concat()))
            .expect("read");
        assert!(value.field("pwd") == Some("test"));
        let mut bytes = STANDARD
            .decode(key.seal(item, &value).expect("new"))
            .expect("decode");
        let (iv, body) = bytes.split_at_mut(12);
        let opened = legacy
            .open_in_place(
                Nonce::try_assume_unique_for_key(iv).expect("iv"),
                Aad::empty(),
                body,
            )
            .expect("old adapter");
        let parsed: serde_json::Value = serde_json::from_slice(opened).expect("JSON");
        assert!(parsed["v"] == 1 && parsed["item"] == item && parsed["values"]["pwd"] == "test");
    }
}
