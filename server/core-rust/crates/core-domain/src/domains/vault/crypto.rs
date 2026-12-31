use super::{Masks, Values, error};
use crate::{Result, legacy_crypto::WorkspaceCipher};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use uuid::Uuid;
use zeroize::Zeroizing;

// One committed snapshot per workspace key, dropped with the key. Never share
// across key replacement, workspace boundaries or cutovers.
pub struct VaultKey(WorkspaceCipher, Mutex<Option<CachedMasks>>);

struct CachedMasks {
    wid: Uuid,
    cut: Uuid,
    epoch: i64,
    masks: Arc<Masks>,
}

#[derive(Serialize, Deserialize)]
struct Envelope<T> {
    v: u8,
    item: String,
    values: T,
}

impl VaultKey {
    /// For the original workspace omit the directory key. Never substitute a generated root.
    pub fn from_root(root: &[u8], directory: Option<&str>) -> Result<Self> {
        Ok(Self(
            WorkspaceCipher::from_root(root, directory)?,
            Mutex::default(),
        ))
    }

    pub fn cached_masks(&self, wid: Uuid, cut: Uuid) -> Option<(i64, Arc<Masks>)> {
        let cache = self.1.lock().unwrap_or_else(|e| e.into_inner());
        let hit = cache.as_ref().filter(|c| c.wid == wid && c.cut == cut)?;
        Some((hit.epoch, hit.masks.clone()))
    }

    /// Only a committed snapshot may replace the cache. A writer reading its
    /// own change passes None: rollback could reuse that epoch for other data.
    pub fn masks_from_rows(
        &self,
        wid: Uuid,
        cut: Uuid,
        committed_epoch: Option<i64>,
        rows: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Arc<Masks>> {
        let mut masks = Masks::default();
        for (id, ciphertext) in rows {
            masks.include(&self.open(&id, &ciphertext)?);
        }
        let masks = Arc::new(masks);
        if let Some(epoch) = committed_epoch {
            let mut cache = self.1.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(old) = cache.as_ref().filter(|c| c.wid == wid && c.cut == cut) {
                if old.epoch == epoch {
                    return Ok(old.masks.clone());
                }
                if old.epoch > epoch {
                    return Ok(masks);
                }
            }
            *cache = Some(CachedMasks {
                wid,
                cut,
                epoch,
                masks: masks.clone(),
            });
        }
        Ok(masks)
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
