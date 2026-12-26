use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    hmac,
};
use std::{io::Read, path::Path};
use zeroize::Zeroizing;

pub struct Secrets(Zeroizing<Vec<u8>>);

impl Secrets {
    /// Follow serviceVault precedence but never create a replacement root.
    pub fn load(dir: &Path, workspace: Option<&str>) -> Result<Self> {
        let key = match std::env::var("NEX_CORE_VAULT_KEY") {
            Ok(value) if !value.is_empty() => {
                let value = Zeroizing::new(value);
                let key =
                    Zeroizing::new(STANDARD.decode(value.as_bytes()).map_err(|_| Error::Key)?);
                if Zeroizing::new(STANDARD.encode(&*key)) != value {
                    return Err(Error::Key);
                }
                key
            }
            Err(std::env::VarError::NotUnicode(_)) => return Err(Error::Key),
            _ => {
                let file = source::regular_file(&dir.join("vault-key.bin"))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if file.metadata()?.permissions().mode() & 0o077 != 0 {
                        return Err(Error::Key);
                    }
                }
                let mut key = Zeroizing::new(Vec::with_capacity(33));
                file.take(33).read_to_end(&mut key)?;
                key
            }
        };
        Self::from_root(&key, workspace)
    }
    pub fn from_root(root: &[u8], workspace: Option<&str>) -> Result<Self> {
        if root.len() != 32 {
            return Err(Error::Key);
        }
        let mut key = Zeroizing::new(root.to_vec());
        if let Some(name) = workspace {
            if name.len() != 64
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
            {
                return Err(Error::Key);
            }
            let derived = hmac::sign(
                &hmac::Key::new(hmac::HMAC_SHA256, root),
                format!("nexbot-workspace-v1:{name}").as_bytes(),
            );
            key.copy_from_slice(derived.as_ref());
        }
        Ok(Self(key))
    }
    fn key(&self) -> Result<LessSafeKey> {
        Ok(LessSafeKey::new(
            UnboundKey::new(&AES_256_GCM, &self.0).map_err(|_| Error::Key)?,
        ))
    }
    pub fn verify(&self, encoded: &str) -> bool {
        self.open(encoded, |_| Ok(())).is_ok()
    }

    /// Process authenticated text without returning a copy of the plaintext.
    pub(super) fn open(&self, encoded: &str, check: impl FnOnce(&str) -> Result<()>) -> Result<()> {
        let mut data = Zeroizing::new(STANDARD.decode(encoded).map_err(|_| Error::Key)?);
        if data.len() < 28 {
            return Err(Error::Key);
        }
        let (iv, body) = data.split_at_mut(12);
        let nonce = Nonce::try_assume_unique_for_key(iv).map_err(|_| Error::Key)?;
        let clear = self
            .key()?
            .open_in_place(nonce, Aad::empty(), body)
            .map_err(|_| Error::Key)?;
        check(std::str::from_utf8(clear).map_err(|_| Error::Invalid)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authenticates_primary_and_derived_ciphertexts() {
        let root = [42; 32];
        let name = "a".repeat(64);
        let main = Secrets::from_root(&root, None).expect("root");
        let other = Secrets::from_root(&root, Some(&name)).expect("derived");
        for (key, wrong) in [(&main, &other), (&other, &main)] {
            let iv = [4; 12];
            let mut msg = b"fixture".to_vec();
            key.key()
                .expect("key")
                .seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut msg)
                .expect("seal");
            let encoded = STANDARD.encode([iv.as_slice(), &msg].concat());
            assert!(key.verify(&encoded));
            assert!(!wrong.verify(&encoded));
            assert!(!key.verify("invalid"));
        }
    }
}
