//! Legacy Core AES-GCM layout is base64(IV || ciphertext || tag).
use crate::{CoreError, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use zeroize::Zeroizing;

pub struct Cipher(LessSafeKey);
impl Cipher {
    /// The composition root supplies the same derived workspace key as the importer.
    pub fn new(workspace_key: &[u8]) -> Result<Self> {
        Ok(Self(LessSafeKey::new(
            UnboundKey::new(&AES_256_GCM, workspace_key).map_err(|_| CoreError::Internal)?,
        )))
    }
    pub fn seal(&self, value: &str) -> Result<String> {
        let mut iv = [0; 12];
        SystemRandom::new()
            .fill(&mut iv)
            .map_err(|_| CoreError::Internal)?;
        let mut data = Zeroizing::new(value.as_bytes().to_vec());
        self.0
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut *data)
            .map_err(|_| CoreError::Internal)?;
        Ok(STANDARD.encode(iv) + &STANDARD.encode(&*data))
    }
    pub fn open(&self, value: &str) -> Result<Zeroizing<String>> {
        let mut bytes = Zeroizing::new(STANDARD.decode(value).map_err(|_| CoreError::Internal)?);
        if bytes.len() < 28 {
            return Err(CoreError::Internal);
        }
        let (iv, data) = bytes.split_at_mut(12);
        let plain = self
            .0
            .open_in_place(
                Nonce::try_assume_unique_for_key(iv).map_err(|_| CoreError::Internal)?,
                Aad::empty(),
                data,
            )
            .map_err(|_| CoreError::Internal)?;
        Ok(Zeroizing::new(
            std::str::from_utf8(plain)
                .map_err(|_| CoreError::Internal)?
                .to_owned(),
        ))
    }
}
pub fn hash(data: impl AsRef<[u8]>) -> String {
    ring::digest::digest(&ring::digest::SHA256, data.as_ref())
        .as_ref()
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect()
}
