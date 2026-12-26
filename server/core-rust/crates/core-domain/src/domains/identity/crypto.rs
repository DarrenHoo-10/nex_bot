use super::*;
use crate::access::SignedEnvelope;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as URL},
};
use core_wire::internal::{ROUTE_VERSION, RouteEnvelope, RouteTarget};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    digest::{SHA256, digest},
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

pub fn sha(bytes: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    out.copy_from_slice(digest(&SHA256, bytes).as_ref());
    out
}
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
pub fn hash(value: &str) -> String {
    hex(&sha(value.as_bytes()))
}
pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut x = [0; N];
    SystemRandom::new()
        .fill(&mut x)
        .map_err(|_| CoreError::Internal)?;
    Ok(x)
}
pub fn token() -> Result<String> {
    Ok(URL.encode(random::<32>()?))
}
pub fn challenge(verifier: &str) -> String {
    URL.encode(sha(verifier.as_bytes()))
}
pub struct Vault(LessSafeKey, Option<hmac::Key>);
impl Vault {
    pub fn new(root: &[u8], workspace: Option<&str>) -> Result<Self> {
        if root.len() != 32 {
            return Err(CoreError::Invalid);
        }
        let mut key = Zeroizing::new(root.to_vec());
        if let Some(name) = workspace {
            if name.len() != 64
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
            {
                return Err(CoreError::Invalid);
            }
            let derived = hmac::sign(
                &hmac::Key::new(hmac::HMAC_SHA256, root),
                format!("nexbot-workspace-v1:{name}").as_bytes(),
            );
            key.copy_from_slice(derived.as_ref());
        }
        Ok(Self(
            LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).map_err(|_| CoreError::Invalid)?),
            workspace
                .is_none()
                .then(|| hmac::Key::new(hmac::HMAC_SHA256, root)),
        ))
    }
    /// Only the public vault can derive an N key. Never expose the root.
    pub fn enrollment_key(&self, issuer: &str, subject: &str) -> Result<Zeroizing<String>> {
        let key = hash(&serde_json::to_string(&(issuer, subject)).map_err(|_| CoreError::Invalid)?);
        let derived = hmac::sign(
            self.1.as_ref().ok_or(CoreError::Forbidden)?,
            format!("nexbot-workspace-v1:{key}").as_bytes(),
        );
        Ok(Zeroizing::new(hex(derived.as_ref())))
    }
    pub fn seal<T: Serialize>(&self, value: &T) -> Result<String> {
        let iv = random::<12>()?;
        let mut data = Zeroizing::new(serde_json::to_vec(value).map_err(|_| CoreError::Internal)?);
        self.0
            .seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut *data)
            .map_err(|_| CoreError::Internal)?;
        Ok(STANDARD.encode([iv.as_slice(), data.as_slice()].concat()))
    }
    pub fn open<T: DeserializeOwned>(&self, value: &str) -> Result<T> {
        let mut bytes = Zeroizing::new(STANDARD.decode(value).map_err(|_| CoreError::Internal)?);
        if bytes.len() < 28 {
            return Err(CoreError::Internal);
        }
        let (iv, data) = bytes.split_at_mut(12);
        let nonce = Nonce::try_assume_unique_for_key(iv).map_err(|_| CoreError::Internal)?;
        let plain = self
            .0
            .open_in_place(nonce, Aad::empty(), data)
            .map_err(|_| CoreError::Internal)?;
        serde_json::from_slice(plain).map_err(|_| CoreError::Internal)
    }
}
pub const TTL: i64 = 10_000;
#[derive(Clone)]
pub struct Key(hmac::Key);
impl Key {
    /// Use a different random key for each destination and direction. Rotating
    /// a key intentionally invalidates all outstanding short-lived proofs.
    pub fn new(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != 32 || bytes.iter().all(|b| *b == 0) {
            return Err(CoreError::Invalid);
        }
        Ok(Self(hmac::Key::new(hmac::HMAC_SHA256, bytes)))
    }
    pub fn load(path: &std::path::Path) -> Result<Self> {
        use std::io::Read;
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Refuse a replaced symlink and avoid blocking on a FIFO before
            // the descriptor's type and permissions can be checked.
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(not(unix))]
        if !path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            return Err(CoreError::Invalid);
        }
        let mut file = options.open(path).map_err(|_| CoreError::Invalid)?;
        let meta = file.metadata().map_err(|_| CoreError::Invalid)?;
        if !meta.is_file() || meta.len() != 32 {
            return Err(CoreError::Invalid);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(CoreError::Invalid);
            }
        }
        let mut key = Zeroizing::new([0u8; 32]);
        file.read_exact(&mut *key).map_err(|_| CoreError::Invalid)?;
        Self::new(&*key)
    }
    pub fn routing_digest(&self, kind: &str, secret: &str) -> String {
        hex(hmac::sign(&self.0, format!("resource/v1/{kind}/{secret}").as_bytes()).as_ref())
    }
    pub fn same_as(&self, other: &Self) -> bool {
        let tag = hmac::sign(&self.0, b"core/identity/key-check");
        hmac::verify(&other.0, b"core/identity/key-check", tag.as_ref()).is_ok()
    }
    pub fn sign(&self, env: &RouteEnvelope) -> Result<Proof> {
        let raw = serde_json::to_vec(env).map_err(|_| CoreError::Internal)?;
        let signature = hmac::sign(&self.0, &raw).as_ref().to_vec();
        Ok(Proof { raw, signature })
    }
    pub fn verify(
        &self,
        signed: SignedEnvelope<'_>,
        env: &RouteEnvelope,
        target: RouteTarget,
        epoch: u64,
        path: &str,
    ) -> Result<()> {
        hmac::verify(&self.0, signed.raw, signed.signature).map_err(|_| CoreError::Unauthorized)?;
        if env.target != target.target
            || env.wid != target.wid
            || env.cut_epoch != epoch
            || env.deadline <= now()
            || env.deadline > now() + TTL + 2_000
            || !matches!(env.nonce.split_once('.'),Some((salt,d)) if salt.split('~').next().is_some_and(|s|s.len()==43) && d==hash(path))
        {
            return Err(CoreError::Unauthorized);
        }
        Ok(())
    }
}
pub struct Proof {
    raw: Vec<u8>,
    signature: Vec<u8>,
}
impl Proof {
    pub fn encode(&self) -> (String, String) {
        (URL.encode(&self.raw), URL.encode(&self.signature))
    }
    pub fn decode(raw: &str, signature: &str) -> Result<Self> {
        if raw.len() > 8192 || signature.len() != 43 {
            return Err(CoreError::Unauthorized);
        }
        Ok(Self {
            raw: URL.decode(raw).map_err(|_| CoreError::Unauthorized)?,
            signature: URL.decode(signature).map_err(|_| CoreError::Unauthorized)?,
        })
    }
    pub fn signed(&self) -> SignedEnvelope<'_> {
        SignedEnvelope {
            raw: &self.raw,
            signature: &self.signature,
        }
    }
}
pub fn envelope(
    target: RouteTarget,
    cut_epoch: u64,
    request_id: Uuid,
    session: Option<&Session>,
    route: String,
    path: &str,
) -> Result<RouteEnvelope> {
    Ok(RouteEnvelope {
        version: ROUTE_VERSION,
        target: target.target,
        wid: target.wid,
        cut_epoch,
        request_id,
        session_id: session.map(|s| s.id.clone()),
        session_version: session.map(|s| s.version),
        route,
        deadline: now() + TTL,
        nonce: format!("{}.{}", token()?, hash(path)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clock_skew_does_not_extend_expired_grants() {
        let target = RouteTarget {
            target: core_wire::internal::Target::Workspace,
            wid: Uuid::new_v4(),
        };
        let key = Key::new(&[17; 32]).unwrap();
        let mut env = envelope(
            target,
            1,
            Uuid::new_v4(),
            None,
            "GET /status".into(),
            "/status",
        )
        .unwrap();
        for (offset, ok) in [(TTL + 1000, true), (TTL + 6000, false), (-1, false)] {
            env.deadline = now() + offset;
            let proof = key.sign(&env).unwrap();
            assert_eq!(
                key.verify(proof.signed(), &env, target, 1, "/status")
                    .is_ok(),
                ok
            );
        }
    }
}
