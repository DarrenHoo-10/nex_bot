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
