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
        match (
            std::env::var_os("CORE_DEVICE_REVIEW_ADDR"),
            std::env::var_os("CORE_DEVICE_REVIEW_KEY"),
        ) {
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
