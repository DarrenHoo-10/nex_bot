use super::*;
use crate::composition::{Destination, SignedWorkspace};
use axum::body::{Body, to_bytes};
use core_domain::domains::finance::{Reply, internal::*};
use core_wire::domains::identity::{ENVELOPE, SIGNATURE};

impl Gateway {
    pub(crate) fn primary_workspace(&self) -> Uuid {
        self.network.primary
    }
    pub(crate) async fn active_finance_delegation(
        &self,
        id: &str,
        issuer: &str,
        subject: &str,
    ) -> Result<u64> {
        let wid = self.primary_workspace();
        let (digest, version) = self
            .read()
            .await?
            .finance_delegation(wid, id, issuer, subject)
            .await?;
        self.bindings.protection.check(&wid.to_string())?;
        self.bindings.protection.check(&digest)?;
        Ok(version)
    }
    pub(crate) async fn revoke_finance(&self, id: &str, call: &Call) -> Result<()> {
        let mut tx = self.write(call).await?;
        tx.lock_owner().await?;
        tx.finance_revoke_local(id, &self.vault).await?;
        self.protected_commit(tx).await
    }
}
impl SignedWorkspace for Gateway {
    fn post<'a>(
        &'a self,
        wid: Uuid,
        request: Destination,
        session: &'a str,
        body: &'a Value,
    ) -> Reply<'a, Value> {
        Box::pin(async move {
            let (path, version) = match request {
                Destination::Accept => (ACCEPT, 0),
                Destination::Verify(v) if v > 0 => (VERIFY, v),
                _ => return Err(CoreError::Unauthorized),
            };
            if wid != self.network.primary || Uuid::parse_str(session).is_err() {
                return Err(CoreError::Forbidden);
            }
            let data = serde_json::to_vec(body).map_err(|_| CoreError::Invalid)?;
            let mut env = envelope(
                self.network.main(),
                self.network.epoch,
                Uuid::new_v4(),
                None,
                format!("POST {path}"),
                path,
            )?;
            let (salt, bound) = env.nonce.split_once('.').ok_or(CoreError::Internal)?;
            env.nonce = format!(
                "{salt}~finance-callback~{session}~{version}~{}.{bound}",
                digest(&data)
            );
            let backend = &self.network.workspace;
            let (raw, signature) = backend.key.sign(&env)?.encode();
            let req = axum::http::Request::post(path)
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header(ENVELOPE, raw)
                .header(SIGNATURE, signature)
                .body(Body::from(data))
                .map_err(|_| CoreError::Internal)?;
            let send = async {
                let response = backend.send(req).await?;
                match response.status().as_u16() {
                    200 => {
                        let bytes = to_bytes(response.into_body(), 4096)
                            .await
                            .map_err(|_| CoreError::Busy)?;
                        serde_json::from_slice(&bytes).map_err(|_| CoreError::Busy)
                    }
                    401 => Err(CoreError::Unauthorized),
                    403 => Err(CoreError::Forbidden),
                    409 => Err(CoreError::Conflict),
                    _ => Err(CoreError::Busy),
                }
            };
            tokio::time::timeout(std::time::Duration::from_secs(60), send)
                .await
                .map_err(|_| CoreError::Timeout)?
        })
    }
}
