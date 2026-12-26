use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use core_domain::legacy_crypto::WorkspaceCipher;
use std::{io::Read, path::Path};
use zeroize::Zeroizing;

pub struct Secrets(WorkspaceCipher);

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
        WorkspaceCipher::from_root(root, workspace)
            .map(Self)
            .map_err(|_| Error::Key)
    }
    pub fn verify(&self, encoded: &str) -> bool {
        self.0.verify(encoded)
    }
    pub(super) fn journal_ids(&self, encoded: &str) -> Result<Vec<String>> {
        #[derive(serde::Deserialize)]
        struct Record {
            id: String,
            plan: serde::de::IgnoredAny,
        }
        let clear = self.0.decrypt(encoded).map_err(|_| Error::Key)?;
        let entries: Vec<Record> = serde_json::from_str(&clear).map_err(|_| Error::Invalid)?;
        entries
            .into_iter()
            .map(|entry| {
                let _ = entry.plan;
                if entry.id.is_empty() {
                    Err(Error::Invalid)
                } else {
                    Ok(entry.id)
                }
            })
            .collect()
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
            let encoded = key.0.encrypt("fixture").expect("encrypt");
            assert!(key.verify(&encoded));
            assert!(!wrong.verify(&encoded));
            assert!(!key.verify("invalid"));
        }
    }
}
