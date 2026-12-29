//! Send one ordinary signed request over the existing legacy transport.
//! Node records a nonce, then rejects the deliberately absent login token.
use super::*;
use core_domain::{
    access::Session,
    domains::identity::{Key, envelope},
};
use core_wire::{
    domains::identity::{ENVELOPE, SIGNATURE},
    internal::{RouteTarget, Target},
};
pub struct Node {
    client: reqwest::Client,
    origin: String,
    outgoing: Key,
}
impl Node {
    #[cfg(any(unix, test))]
    fn build(client: reqwest::ClientBuilder, origin: String, outgoing: Key) -> Result<Self> {
        let client = client
            .no_proxy()
            .http1_only()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|_| BUSY)?;
        Ok(Self {
            client,
            origin,
            outgoing,
        })
    }
    #[cfg(unix)]
    pub fn private(path: std::path::PathBuf, uid: u32, outgoing: Key) -> Result<Self> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let meta = path.symlink_metadata().map_err(|_| BUSY)?;
        require(
            path.is_absolute()
                && meta.file_type().is_socket()
                && meta.uid() == uid
                && meta.mode() & 0o007 == 0,
        )?;
        Self::build(
            reqwest::Client::builder().unix_socket(path),
            "http://localhost".into(),
            outgoing,
        )
    }
    #[cfg(test)]
    pub fn fixture(port: u16, outgoing: Key) -> Result<Self> {
        Self::build(
            reqwest::Client::builder(),
            format!("http://127.0.0.1:{port}"),
            outgoing,
        )
    }
    pub(super) async fn verify(&self, wid: Uuid, epoch: u64, request_id: Uuid) -> Result<()> {
        const PATH: &str = "/api/todos";
        let session = Session {
            id: format!("cut-probe-{request_id}"),
            version: 1,
        };
        let env = envelope(
            RouteTarget {
                target: Target::Legacy,
                wid,
            },
            epoch,
            request_id,
            Some(&session),
            format!("GET {PATH}"),
            PATH,
        )
        .map_err(|_| BUSY)?;
        let (encoded, signature) = self.outgoing.sign(&env).map_err(|_| BUSY)?.encode();
        let mut response = self
            .client
            .get(format!("{}{PATH}", self.origin))
            .header(ENVELOPE, encoded)
            .header(SIGNATURE, signature)
            .send()
            .await
            .map_err(|_| BUSY)?;
        require(response.status() == 401)?;
        let mut body = Vec::new();
        while let Some(bytes) = response.chunk().await.map_err(|_| BUSY)? {
            require(bytes.len() + body.len() <= 4096)?;
            body.extend_from_slice(&bytes);
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Refusal {
            error: String,
        }
        let r: Refusal = serde_json::from_slice(&body).map_err(|_| DENIED)?;
        require(r.error == "登录已失效，请重新登录")
    }
}
