//! Private, opt-in device review channel. No browser/HTTP route. A fresh
//! server challenge is valid only for the one request on that connection.
//! The client's own random id binds the reply. No evidence text on the wire.
use super::{ReceiptReview, Resolution};
use crate::{
    CoreError, Result,
    domains::identity::{Key, Proof, envelope, hash},
};
use core_wire::internal::{RouteEnvelope, RouteTarget, Target};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{net::SocketAddr, path::PathBuf};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    List {
        after: Option<(i64, String)>,
    },
    Close {
        review: ReceiptReview,
        resolution: Resolution,
        evidence_hash: String,
    },
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Reply {
    Pending { reviews: Vec<ReceiptReview> },
    Closed,
    Conflict,
    Unavailable,
}

pub struct Endpoint {
    pub addr: SocketAddr,
    pub key: Key,
}
impl Endpoint {
    pub fn configured() -> Result<Option<Self>> {
        Self::from_config(
            std::env::var_os("CORE_DEVICE_REVIEW_ADDR"),
            std::env::var_os("CORE_DEVICE_REVIEW_KEY"),
        )
    }
    fn from_config(
        addr: Option<std::ffi::OsString>,
        path: Option<std::ffi::OsString>,
    ) -> Result<Option<Self>> {
        match (addr, path) {
            (None, None) => Ok(None),
            (Some(addr), Some(path)) => {
                let addr: SocketAddr = addr
                    .to_str()
                    .and_then(|v| v.parse().ok())
                    .ok_or(CoreError::Invalid)?;
                let path = PathBuf::from(path);
                if !addr.ip().is_loopback() || addr.port() == 0 || !path.is_absolute() {
                    return Err(CoreError::Invalid);
                }
                Ok(Some(Self {
                    addr,
                    key: Key::load(&path)?,
                }))
            }
            _ => Err(CoreError::Invalid),
        }
    }
}
pub struct Channel {
    pub key: Key,
    pub wid: Uuid,
    pub epoch: u64,
}
const COMMAND: &str = "D04 device-review request";
const RESPONSE: &str = "D04 device-review response";
const LIMIT: usize = 256 * 1024;
impl Channel {
    fn target(&self) -> RouteTarget {
        RouteTarget {
            wid: self.wid,
            target: Target::Workspace,
        }
    }
    async fn send<T: Serialize>(
        &self,
        s: &mut TcpStream,
        purpose: &str,
        id: Uuid,
        data: &T,
    ) -> Result<()> {
        let body = serde_json::to_string(data).map_err(|_| CoreError::Invalid)?;
        let env = envelope(
            self.target(),
            self.epoch,
            id,
            None,
            purpose.into(),
            &hash(&body),
        )?;
        let (header, sig) = self.key.sign(&env)?.encode();
        let bytes = serde_json::to_vec(&(header, sig, body)).map_err(|_| CoreError::Invalid)?;
        if bytes.len() > LIMIT {
            return Err(CoreError::TooLarge);
        }
        s.write_u32(bytes.len() as u32)
            .await
            .map_err(|_| CoreError::Busy)?;
        s.write_all(&bytes).await.map_err(|_| CoreError::Busy)
    }
    async fn receive<T: DeserializeOwned>(
        &self,
        s: &mut TcpStream,
        purpose: &str,
        id: Uuid,
    ) -> Result<T> {
        let n = s.read_u32().await.map_err(|_| CoreError::Busy)? as usize;
        if n > LIMIT {
            return Err(CoreError::TooLarge);
        }
        let mut bytes = vec![0; n];
        s.read_exact(&mut bytes)
            .await
            .map_err(|_| CoreError::Busy)?;
        let (header, sig, body): (String, String, String) =
            serde_json::from_slice(&bytes).map_err(|_| CoreError::Invalid)?;
        let proof = Proof::decode(&header, &sig)?;
        let env: RouteEnvelope =
            serde_json::from_slice(proof.signed().raw).map_err(|_| CoreError::Unauthorized)?;
        self.key.verify(
            proof.signed(),
            &env,
            self.target(),
            self.epoch,
            &hash(&body),
        )?;
        if env.version != 1
            || env.request_id != id
            || env.route != purpose
            || env.session_id.is_some()
            || env.session_version.is_some()
        {
            return Err(CoreError::Unauthorized);
        }
        serde_json::from_str(&body).map_err(|_| CoreError::Invalid)
    }
    pub async fn request(&self, s: &mut TcpStream, request: &Request) -> Result<Reply> {
        let challenge = Uuid::from_u128(s.read_u128().await.map_err(|_| CoreError::Busy)?);
        let id = Uuid::new_v4();
        self.send(s, COMMAND, challenge, &(id, request)).await?;
        self.receive(s, RESPONSE, id).await
    }
    pub async fn accept(&self, s: &mut TcpStream) -> Result<(Uuid, Request)> {
        let challenge = Uuid::new_v4();
        s.write_u128(challenge.as_u128())
            .await
            .map_err(|_| CoreError::Busy)?;
        self.receive(s, COMMAND, challenge).await
    }
    pub async fn reply(&self, s: &mut TcpStream, id: Uuid, reply: Reply) -> Result<()> {
        self.send(s, RESPONSE, id, &reply).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn configured(addr: &str, path: &Path) -> Result<Option<Endpoint>> {
        Endpoint::from_config(Some(addr.into()), Some(path.into()))
    }

    #[test]
    fn review_requires_both_options_and_an_absolute_key_on_loopback() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let key = file.path();
        std::fs::write(key, [1; 32]).unwrap();
        assert!(matches!(Endpoint::from_config(None, None), Ok(None)));
        let addr = "127.0.0.1:8912";
        assert!(matches!(
            Endpoint::from_config(Some(addr.into()), None),
            Err(CoreError::Invalid)
        ));
        assert!(matches!(
            Endpoint::from_config(None, Some(key.into())),
            Err(CoreError::Invalid)
        ));
        assert!(matches!(
            configured(addr, Path::new("review.key")),
            Err(CoreError::Invalid)
        ));
        for invalid in [
            "0.0.0.0:8912",
            "[::]:8912",
            "192.0.2.1:8912",
            "localhost:8912",
            "127.0.0.1:0",
            "[::1]:0",
        ] {
            assert!(matches!(configured(invalid, key), Err(CoreError::Invalid)));
        }
        for valid in [addr, "[::1]:8912"] {
            assert_eq!(
                configured(valid, key).unwrap().unwrap().addr,
                valid.parse::<SocketAddr>().unwrap()
            );
        }
    }

    #[test]
    fn review_rejects_wrong_size_zero_and_symlink_keys() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("secret");
        let addr = "127.0.0.1:8912";
        for bytes in [vec![1; 31], vec![1; 33], vec![0; 32], vec![1; 32]] {
            std::fs::write(&key, &bytes).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
            }
            if bytes == vec![1; 32] {
                assert!(configured(addr, &key).unwrap().is_some());
            } else {
                assert!(matches!(configured(addr, &key), Err(CoreError::Invalid)));
            }
        }
        let link = dir.path().join("symlink");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&key, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&key, &link).unwrap();
        assert!(matches!(configured(addr, &link), Err(CoreError::Invalid)));
    }

    #[cfg(unix)]
    #[test]
    fn review_requires_private_unix_key_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path();
        std::fs::write(path, [1; 32]).unwrap();
        for mode in [0o640, 0o644, 0o601] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(matches!(Key::load(path), Err(CoreError::Invalid)));
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(Key::load(path).is_ok());
    }

    #[tokio::test]
    async fn review_rejects_a_byte_for_byte_replay_on_a_second_connection() {
        use tokio::net::TcpListener;
        let channel = Channel {
            key: Key::new(&[1; 32]).unwrap(),
            wid: Uuid::new_v4(),
            epoch: 1,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = async {
            let (mut first, _) = listener.accept().await.unwrap();
            let (id, request) = channel.accept(&mut first).await.unwrap();
            assert!(matches!(request, Request::List { after: None }));
            channel
                .reply(&mut first, id, Reply::Pending { reviews: vec![] })
                .await
                .unwrap();
            let (mut second, _) = listener.accept().await.unwrap();
            assert!(matches!(
                channel.accept(&mut second).await,
                Err(CoreError::Unauthorized)
            ));
        };
        let tap = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = async {
            let mut socket = TcpStream::connect(tap.local_addr().unwrap()).await.unwrap();
            assert!(matches!(
                channel
                    .request(&mut socket, &Request::List { after: None })
                    .await,
                Ok(Reply::Pending { .. })
            ));
        };
        let relay = async {
            let (mut peer, _) = tap.accept().await.unwrap();
            let mut first = TcpStream::connect(addr).await.unwrap();
            let challenge = first.read_u128().await.unwrap();
            peer.write_u128(challenge).await.unwrap();
            let n = peer.read_u32().await.unwrap();
            assert!(n as usize <= LIMIT);
            let mut packet = n.to_be_bytes().to_vec();
            packet.resize(4 + n as usize, 0);
            peer.read_exact(&mut packet[4..]).await.unwrap();
            first.write_all(&packet).await.unwrap();
            let n = first.read_u32().await.unwrap();
            peer.write_u32(n).await.unwrap();
            let mut reply = vec![0; n as usize];
            first.read_exact(&mut reply).await.unwrap();
            peer.write_all(&reply).await.unwrap();
            let mut second = TcpStream::connect(addr).await.unwrap();
            assert_ne!(second.read_u128().await.unwrap(), challenge);
            second.write_all(&packet).await.unwrap();
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(server, client, relay)
        })
        .await
        .unwrap();
    }
}
