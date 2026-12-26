//! The encrypted text format shared by personal-os/store.ts and workspaces.ts.
//! Callers own key loading and any application-level envelope validation.
//! Keep signing keys separate. This type intentionally has no Debug or Clone.
//!
//! Zeroizing covers the owned effective key, frame and returned plaintext
//! string. In ring 0.17.14 the HMAC Key/Tag and AES-GCM LessSafeKey (including
//! the expanded key) are not zeroized on drop. Their internal copies and
//! caller-owned inputs and deserialized fields are outside this boundary.

use crate::{CoreError, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Serialize, de::DeserializeOwned};
use std::io::{self, Write};
use zeroize::Zeroizing;

const KEY_LEN: usize = 32;

/// First pass over a JSON envelope. Count UTF-8 bytes without retaining any.
#[derive(Default)]
struct Size(usize);

impl Write for Size {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_add(bytes.len())
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A single workspace's vault key. Only the effective key is kept, in a
/// zeroizing allocation. The caller remains responsible for the input key.
pub struct WorkspaceCipher(Zeroizing<Vec<u8>>);

impl WorkspaceCipher {
    /// Pass None for the primary workspace. Other workspaces use the original
    /// server-owned directory name (64 lowercase hex digits), never a wid,
    /// a filesystem path or a subject supplied by a client.
    pub fn from_root(root: &[u8], directory: Option<&str>) -> Result<Self> {
        let Some(name) = directory else {
            return Self::from_workspace_key(root);
        };
        if root.len() != KEY_LEN
            || name.len() != 64
            || !name.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(CoreError::Invalid);
        }
        let derived = hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, root),
            format!("nexbot-workspace-v1:{name}").as_bytes(),
        );
        Self::from_workspace_key(derived.as_ref())
    }

    /// For a worker provisioned with just its already-derived key. Do not
    /// derive a second time or send the service root to that worker.
    pub fn from_workspace_key(key: &[u8]) -> Result<Self> {
        if key.len() != KEY_LEN {
            return Err(CoreError::Invalid);
        }
        Ok(Self(Zeroizing::new(key.to_vec())))
    }

    fn aead(&self) -> Result<LessSafeKey> {
        UnboundKey::new(&AES_256_GCM, &self.0)
            .map(LessSafeKey::new)
            .map_err(|_| CoreError::Internal)
    }

    /// Standard padded Base64 of IV (12 bytes), ciphertext, and tag (16 bytes).
    /// The legacy store encrypts UTF-8 text, including Base64 text for files.
    pub fn encrypt(&self, text: &str) -> Result<String> {
        self.seal(text.len(), |dst| {
            dst.copy_from_slice(text.as_bytes());
            Ok(())
        })
    }

    fn seal(&self, len: usize, fill: impl FnOnce(&mut [u8]) -> Result<()>) -> Result<String> {
        let mut iv = [0; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut iv)
            .map_err(|_| CoreError::Internal)?;
        // Give the producer a fixed slice in the final zeroizing frame.
        // No allocation containing plaintext can be released by Vec growth.
        let end = NONCE_LEN.checked_add(len).ok_or(CoreError::Internal)?;
        let size = end
            .checked_add(AES_256_GCM.tag_len())
            .ok_or(CoreError::Internal)?;
        let mut frame = Zeroizing::new(vec![0; size]);
        frame[..NONCE_LEN].copy_from_slice(&iv);
        fill(&mut frame[NONCE_LEN..end])?;
        let tag = self
            .aead()?
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(iv),
                Aad::empty(),
                &mut frame[NONCE_LEN..end],
            )
            .map_err(|_| CoreError::Internal)?;
        frame[end..].copy_from_slice(tag.as_ref());
        Ok(STANDARD.encode(&*frame))
    }

    /// All decoding, authentication and text errors have the same public error.
    pub fn decrypt(&self, encoded: &str) -> Result<Zeroizing<String>> {
        self.with_plaintext(encoded, |s| Ok(Zeroizing::new(s.to_owned())))
    }

    /// Authenticate and check UTF-8 without returning or copying the plaintext.
    pub fn verify(&self, encoded: &str) -> bool {
        self.with_plaintext(encoded, |_| Ok(())).is_ok()
    }

    /// Convenience for typed envelopes. The domain still checks item IDs,
    /// versions and other invariants after decoding. Serialize is called twice.
    /// If the encoded length changes between passes the operation fails.
    pub fn encrypt_json<T: Serialize + ?Sized>(&self, value: &T) -> Result<String> {
        let mut size = Size::default();
        serde_json::to_writer(&mut size, value).map_err(|_| CoreError::Internal)?;
        self.seal(size.0, |mut dst| {
            // Write for &mut [u8] advances the slice and errors on overflow.
            serde_json::to_writer(&mut dst, value).map_err(|_| CoreError::Internal)?;
            if !dst.is_empty() {
                return Err(CoreError::Internal);
            }
            Ok(())
        })
    }

    /// The caller owns the decoded fields and their cleanup.
    pub fn decrypt_json<T: DeserializeOwned>(&self, encoded: &str) -> Result<T> {
        self.with_plaintext(encoded, |s| {
            serde_json::from_str(s).map_err(|_| CoreError::Internal)
        })
    }

    fn with_plaintext<T>(&self, encoded: &str, read: impl FnOnce(&str) -> Result<T>) -> Result<T> {
        let mut frame = Zeroizing::new(STANDARD.decode(encoded).map_err(|_| CoreError::Internal)?);
        if frame.len() < NONCE_LEN + AES_256_GCM.tag_len() {
            return Err(CoreError::Internal);
        }
        let (iv, sealed) = frame.split_at_mut(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(iv).map_err(|_| CoreError::Internal)?;
        let plain = self
            .aead()?
            .open_in_place(nonce, Aad::empty(), sealed)
            .map_err(|_| CoreError::Internal)?;
        read(std::str::from_utf8(plain).map_err(|_| CoreError::Internal)?)
    }
}
